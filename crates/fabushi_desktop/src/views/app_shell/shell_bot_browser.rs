//! AppShell bridge for built-in CEF `BotBrowserOrchestrator`, strictly-local Bot Assist cards,
//! in-process local-first `FabushiBotHost`, and client-side Zero-Knowledge E2EE User Vault sync.
//!
//! Security Red Lines:
//! 1. Every Bot Assist card (`VaultLogin`, `ReuseConfirm`, `QrLogin`, `ClickCaptcha`) and every
//!    credential submission/approval/click action executes strictly in-process and locally.
//!    Nothing here ever touches `send_message_durable`, `send_rich_text_options`, `upload_media`,
//!    or `fabushi_proto::message::MessageContent`.
//! 2. `/vault-setup`, `/vault-unlock`, `/vault-recover`, `/vault-sync` commands are intercepted
//!    at the top of `append_outgoing_text` before chat stage insertion or `send_message_durable`,
//!    and passphrases/recovery keys NEVER leave the local device.
//! 3. Passwords/TOTP, browser profile cookies, and AI OAuth subscriptions are encrypted and
//!    decrypted ONLY client-side via `bot_browser::e2ee_sync`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bot_browser::e2ee_sync::{
    AccountSyncWrapKey, AiOauthVaultBundle, Argon2KdfParams, BrowserProfileSnapshot,
    DeviceKeyTransfer, DeviceSyncKeypair, EncryptedVaultBlob, USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1,
    USER_VAULT_KDF_ALG_ARGON2ID, USER_VAULT_KDF_ALG_SPLIT_KEY_V2, UnlockedUserVaultKey,
    UserVaultCategory, UserVaultCrypto, UserVaultKeyEnvelope, derive_split_key,
};
use bot_browser::orchestrator::{BotBrowserOrchestrator, OrchestratorConfig};
use bot_browser::vault::{
    CredentialVault, FileMasterKeyStore, SystemKeyringMasterKeyStore, VaultSyncCredentialPayload,
};
use bot_browser::{
    AssistCardPayload, AssistCardStatus, AutomationScriptApp, BotBrowserError, BotBrowserEvent,
    BrowserControlMode, BrowserSessionBackend, CredentialMeta, ReusePolicy,
};
use fabushi_harness::gateway::ClientSubscriptionSyncItem;
use fabushi_harness::{
    BotActivityKind, BotActivityStatus, RecordBotActivityInput, UpsertBotActivityTopicInput,
    derive_topic_title_from_prompt, humanize_tool_activity_title, summarize_activity_text,
};
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, WeakEntity};
use fabushi_agent::fabushi_bot::{
    FabushiBotHost, FabushiBotProvisionSpec, OFFICIAL_DEFAULT_AGENT_ID,
    OFFICIAL_DEFAULT_BOT_USER_ID,
};
use fabushi_agent::hermes::browser_session::BrowserSessionRegistry;
use fabushi_agent::hermes::progress::{
    HermesPlanStepStatus, completed_step_label, enrich_completed_step_detail, extract_step_detail,
    extract_thought_title, human_step_label, tool_review_label,
};
use fabushi_agent::hermes::security::ApprovalMode;
use fabushi_agent::hermes::skills::{CreateSkillRequest, SkillOrigin};
use fabushi_agent::hermes::toolsets::ToolsetPreset;
use fabushi_agent::hermes::{
    BackgroundWatchTask, HermesEngineConfig, HermesEvent, HermesTurnRequest, WakeupEvent,
    WakeupReason, WatchRuntimeEvent, WatchTaskKind, WatchTaskStatus,
};
use fabushi_agent::mcp::McpRegistry;
use fabushi_client::AccountScopeKey;
use fabushi_core::types::ChatId;
use fabushi_proto::CREATOR_STUDIO_BOT_USER_ID;
use fabushi_proto::miniapp_contracts::{
    BOTFATHER_USER_ID, FabushiBotSummaryDto, PublicBotRuntimeBundleDto, derive_safe_agent_id,
};
use fabushi_proto::user_vault::{
    ApproveDeviceSyncRequest, ArchiveLocalBotReplyRequest, Argon2KdfParamsDto,
    DeviceSyncRequestBody, USER_VAULT_CATEGORY_PASSWORD, UpgradeSplitKeyRequest,
    UpsertUserVaultItemRequest, UserVaultKeyEnvelopeDto,
};
use parking_lot::RwLock as SyncRwLock;
use zeroize::{Zeroize as _, Zeroizing};

use crate::app::preferences::{AppPreferences, BotExecutionMode, CloudHostingCredentialMode};

use crate::components::bots::bot_attach_web_view::{
    extract_projected_miniapp_short_name, format_miniapp_tool_display_label,
};
use crate::i18n::tr_str;
use crate::views::app_shell::local_miniapp_bridge::{
    ActiveOverlayMiniAppSnapshot, CompositeDesktopPlatformImBridge, LocalDesktopMiniAppBridge,
    build_bound_miniapp_contexts_for_bot,
};
use crate::views::app_shell::local_subscription_bridge::{
    discover_local_subscriptions_for_server, discovered_subscriptions_fingerprint,
    has_usable_local_fabushi_provider_for_user, hydrate_local_subscriptions_into_fabushi_for_user,
};
use crate::views::app_shell::shell_actions::{peer_avatar_color, resolve_active_target_chat_id};
use crate::views::app_shell::shell_settings_sync::format_ms_human;
use crate::views::app_shell::shell_state::{
    LocalMiniAppBridgeState, miniapp_cache_key, reconcile_stage_message_list,
};
use crate::views::app_shell::shell_truth::ClientCallFence;
use crate::views::app_shell::shell_truth::{derive_initials, format_authoritative_timestamp};
use crate::views::auth::PendingAuthVaultBootstrap;
use crate::views::browser::{ActiveBrowserInput, BrowserWorkspace, BrowserWorkspaceConfig};
use crate::views::chat_sidebar::DialogDeliveryStatus;
use crate::views::nav_rail::NavDestination;
use crate::views::openbot::steps_and_trace::{
    AgentStepEntry, AgentStepKind, TRACE_HUE_BANDS, TraceSpanIcon, TraceSpanItem, TraceSpanKind,
    TraceWaterfallState,
};
use crate::views::settings::sections::{PendingDeviceSyncRow, VaultCustodyStatus};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};
use crate::views::stage::cards::{
    AgentPlanCardModel, AgentPlanStepItem, AgentPlanStepStatus, BOT_ASSIST_LOCAL_MSG_ID_BASE,
    BotAssistCardAction, DeliveryStatus, InlineButtonType, InlineKeyboardButton, MessageContent,
    MessageDirection, MessageItemModel, ServiceType,
};

pub const MAX_PROFILE_BUNDLE_BYTES: usize = 16 * 1024 * 1024;
const AI_OAUTH_VAULT_ITEM_KEY: &str = "subscriptions_v1";
const MAX_CONSECUTIVE_AUTO_WAKEUPS: u32 = 12;

/// Ephemeral in-memory X25519 Device Trust Ring session awaiting approval from a trusted device.
/// Secret keypair is strictly zeroized on drop and never persisted or serialized.
pub struct PendingDeviceSyncSession {
    pub request_id: String,
    pub verification_code: String,
    pub expires_at: i64,
    pub keypair: Option<DeviceSyncKeypair>,
}

impl std::fmt::Debug for PendingDeviceSyncSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingDeviceSyncSession")
            .field("request_id", &self.request_id)
            .field("verification_code", &self.verification_code)
            .field("expires_at", &self.expires_at)
            .field("has_keypair", &self.keypair.is_some())
            .finish()
    }
}

/// Deferred continuation turn queued when the user clicks "I'm done" / "我已完成" while
/// a non-blocking local turn (e.g. `wait_for_finish: false`) is still finishing its reply.
#[derive(Clone, Debug)]
pub struct PendingBrowserTakeoverResume {
    pub target: LocalFabushiBotTarget,
    pub hermes_session_id: Option<String>,
    pub prompt: String,
}

/// Maximum size per single attachment copied into a local bot workspace (200 MiB).
const MAX_STAGED_ATTACHMENT_BYTES: u64 = 200 * 1024 * 1024;

/// Metadata for a user-uploaded file/voice/audio/media attachment sent in a chat turn,
/// staged into the target local bot's workspace so tools (`read_file`, `search_files`,
/// `terminal`, `execute_code`, `speech_to_text`) can access it within `SecurityEngine`
/// workspace confinement.
#[derive(Clone, Debug)]
pub struct LocalTurnAttachment {
    pub local_path: PathBuf,
    pub file_name: String,
    pub mime_type: String,
    pub size_bytes: u64,
    /// One of `"photo"`, `"video"`, `"audio"`, `"voice"`, `"document"`.
    pub kind: &'static str,
    pub file_id: Option<String>,
    pub duration_secs: Option<u32>,
    /// Optional speech-to-text transcript for voice/audio attachments.
    pub transcript: Option<String>,
}

/// Result of staging a [`LocalTurnAttachment`] into a bot's workspace directory.
#[derive(Clone, Debug)]
pub struct StagedWorkspaceAttachment {
    pub file_name: String,
    pub relative_path: String,
    pub workspace_path: PathBuf,
    pub mime_type: String,
    pub size_bytes: u64,
    pub kind: &'static str,
    pub file_id: Option<String>,
    pub duration_secs: Option<u32>,
    pub transcript: Option<String>,
}

pub fn sanitize_attachment_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(raw)
        .trim();
    let mut cleaned = String::with_capacity(base.len().min(160));
    for ch in base.chars() {
        if ch == '/'
            || ch == '\\'
            || ch == ':'
            || ch == '\0'
            || ch.is_control()
            || matches!(ch, '<' | '>' | '"' | '|' | '?' | '*')
        {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let cleaned = cleaned.replace("..", "_");
    let cleaned = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if cleaned.is_empty() {
        return "attachment.bin".to_string();
    }
    if cleaned.chars().count() <= 160 {
        return cleaned.to_string();
    }
    // Preserve extension while capping long filenames.
    if let Some(dot_idx) = cleaned.rfind('.') {
        let ext = &cleaned[dot_idx..];
        let ext_chars = ext.chars().count();
        if ext_chars <= 20 && dot_idx > 0 {
            let stem_keep = 160usize.saturating_sub(ext_chars);
            let stem: String = cleaned[..dot_idx].chars().take(stem_keep).collect();
            if !stem.is_empty() {
                return format!("{stem}{ext}");
            }
        }
    }
    cleaned.chars().take(160).collect()
}

pub fn format_attachment_size_human(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

fn collapse_and_truncate_single_line(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for word in raw.split_whitespace() {
        if !out.is_empty() {
            if count >= max_chars {
                truncated = true;
                break;
            }
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count >= max_chars {
                truncated = true;
                break;
            }
            out.push(ch);
            count += 1;
        }
        if truncated {
            break;
        }
    }
    if truncated {
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('…');
    }
    out
}

fn extract_workflow_run_summary(report: &fabushi_harness::workflows::WorkflowRunReport) -> String {
    for trace in report.traces.iter().rev() {
        if let Some(resp) = trace
            .output
            .as_ref()
            .and_then(|v| v.as_object())
            .and_then(|obj| obj.get("response").or_else(|| obj.get("response_text")))
            .and_then(|v| v.as_str())
        {
            let compact = collapse_and_truncate_single_line(resp, 160);
            if !compact.is_empty() {
                return compact;
            }
        }
        if let Some(stdout) = trace.stdout_preview.as_deref() {
            let compact = collapse_and_truncate_single_line(stdout, 160);
            if !compact.is_empty() {
                return compact;
            }
        }
    }
    format!(
        "{} · {} Token · {}ms",
        report.runtime, report.llm_tokens_used, report.duration_ms
    )
}

fn resolve_canonical_activity_bot_id(
    shell: &AppShell,
    active_bot: Option<&FabushiBotSummaryDto>,
    raw_bot_id: &str,
) -> String {
    let trimmed = raw_bot_id.trim();
    if trimmed.parse::<i64>().is_ok_and(|id| id > 0) {
        return trimmed.to_string();
    }
    if let Some(uid) = trimmed
        .strip_prefix("bot-")
        .or_else(|| trimmed.strip_prefix("bot_"))
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&id| id > 0)
    {
        return uid.to_string();
    }
    if trimmed.eq_ignore_ascii_case(OFFICIAL_DEFAULT_AGENT_ID) {
        return OFFICIAL_DEFAULT_BOT_USER_ID.to_string();
    }
    let effective_agent_id = shell
        .bot_fusion
        .agent_map
        .iter()
        .find(|(_, openbot_id)| openbot_id.as_str() == trimmed)
        .map(|(fab_key, _)| fab_key.as_str())
        .unwrap_or(trimmed);
    if effective_agent_id.eq_ignore_ascii_case(OFFICIAL_DEFAULT_AGENT_ID) {
        return OFFICIAL_DEFAULT_BOT_USER_ID.to_string();
    }
    if let Some(fab) = active_bot {
        if fab.bot_user_id > 0 && fab.agent_id.trim().eq_ignore_ascii_case(effective_agent_id) {
            return fab.bot_user_id.to_string();
        }
    }
    if let Some(fab) = shell
        .miniapps
        .fabushi_bots
        .iter()
        .find(|b| b.bot_user_id > 0 && b.agent_id.trim().eq_ignore_ascii_case(effective_agent_id))
    {
        return fab.bot_user_id.to_string();
    }
    trimmed.to_string()
}

fn resolve_workflow_target_bot_id(
    shell: &mut AppShell,
    active_bot: Option<&FabushiBotSummaryDto>,
    workflow_id: &str,
    owner_bot_id: Option<String>,
) -> Option<String> {
    let raw = owner_bot_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            shell
                .ensure_fabushi_harness()
                .workflow_service()
                .get_workflow(workflow_id)
                .ok()
                .flatten()
                .and_then(|r| r.owner_bot_id)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })?;
    Some(resolve_canonical_activity_bot_id(shell, active_bot, &raw))
}

fn active_bot_matches_target(fab: &FabushiBotSummaryDto, target_bot_id: &str) -> bool {
    let target = target_bot_id.trim();
    if target.is_empty() {
        return true;
    }
    if fab.bot_user_id > 0 {
        let uid_str = fab.bot_user_id.to_string();
        if target == uid_str {
            return true;
        }
        let stripped = target
            .strip_prefix("bot-")
            .or_else(|| target.strip_prefix("bot_"))
            .unwrap_or(target)
            .trim();
        if stripped == uid_str {
            return true;
        }
    }
    !fab.agent_id.trim().is_empty() && target.eq_ignore_ascii_case(fab.agent_id.trim())
}

fn classify_tool_activity_kind(tool_name: &str) -> BotActivityKind {
    let lower = tool_name.to_ascii_lowercase();
    if lower.contains("memory") || lower.contains("honcho") {
        BotActivityKind::Memory
    } else if lower.contains("skill") {
        BotActivityKind::Skill
    } else if lower.contains("workflow") {
        BotActivityKind::Workflow
    } else if lower.contains("cron") || lower.contains("routine") {
        BotActivityKind::Routine
    } else {
        BotActivityKind::Tool
    }
}

fn format_completed_tool_activity_title(step_label: Option<&str>, tool_name: &str) -> String {
    if let Some(raw) = step_label.map(str::trim).filter(|s| !s.is_empty()) {
        let stripped = raw
            .strip_prefix("正在")
            .or_else(|| raw.strip_prefix("Running "))
            .unwrap_or(raw)
            .trim();
        if !stripped.is_empty() {
            return stripped.to_string();
        }
    }
    tool_name.trim().to_string()
}

fn extract_tool_output_activity_snippet(output: &str, max_chars: usize) -> String {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('{') {
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(trimmed)
        {
            for key in ["summary", "message", "result", "title", "name", "url", "path"] {
                if let Some(s) = map.get(key).and_then(|v| v.as_str()) {
                    let compact = collapse_and_truncate_single_line(s, max_chars);
                    if !compact.is_empty() {
                        return compact;
                    }
                }
            }
        }
        return String::new();
    }
    if trimmed.starts_with('[') {
        if serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
            || trimmed.starts_with("[{")
            || trimmed.starts_with("[\"")
            || trimmed.starts_with("[ {")
        {
            return String::new();
        }
    }
    collapse_and_truncate_single_line(trimmed, max_chars)
}

fn record_workflow_run_activity_topic(
    store: &fabushi_harness::BotActivityStore,
    bot_id: &str,
    workflow_id: &str,
    workflow_name: &str,
    summary: &str,
    status: BotActivityStatus,
    report: &fabushi_harness::workflows::WorkflowRunReport,
    is_zh: bool,
) {
    let topic_id = format!("wfrun:{}", report.run_id);
    let started_ms = report.started_at_ms;
    let finished_ms = report.finished_at_ms.unwrap_or(started_ms).max(started_ms);
    let _ = store.upsert_topic(UpsertBotActivityTopicInput {
        topic_id: topic_id.clone(),
        bot_id: bot_id.to_string(),
        kind: BotActivityKind::Workflow,
        title: workflow_name.to_string(),
        summary: summary.to_string(),
        status,
        is_scheduled: true,
        source_ref: Some(workflow_id.to_string()),
        created_at_ms: Some(started_ms),
        updated_at_ms: Some(finished_ms),
    });
    let _ = store.record(RecordBotActivityInput {
        bot_id: bot_id.to_string(),
        kind: BotActivityKind::Workflow,
        title: if is_zh {
            "任务已发起".to_string()
        } else {
            "Task initiated".to_string()
        },
        detail: if report.trigger_source == "schedule" {
            if is_zh {
                "按计划自动触发执行".to_string()
            } else {
                "Triggered by schedule".to_string()
            }
        } else if is_zh {
            "开始执行自动化流程".to_string()
        } else {
            "Started automation run".to_string()
        },
        status: BotActivityStatus::Completed,
        source_ref: Some(workflow_id.to_string()),
        topic_id: Some(topic_id.clone()),
        created_at_ms: Some(started_ms),
    });
    if report.traces.is_empty() {
        let _ = store.record(RecordBotActivityInput {
            bot_id: bot_id.to_string(),
            kind: BotActivityKind::Workflow,
            title: workflow_name.to_string(),
            detail: summary.to_string(),
            status,
            source_ref: Some(workflow_id.to_string()),
            topic_id: Some(topic_id),
            created_at_ms: Some(finished_ms),
        });
        return;
    }
    for trace in &report.traces {
        let step_status = match trace.status.trim().to_ascii_lowercase().as_str() {
            "failed" | "error" | "timeout" => BotActivityStatus::Failed,
            "paused" | "paused_for_approval" | "paused_for_takeover" => BotActivityStatus::Paused,
            "running" => BotActivityStatus::Running,
            _ => BotActivityStatus::Completed,
        };
        let step_detail = trace
            .error
            .as_deref()
            .or(trace.checkpoint_reason.as_deref())
            .or(trace.stderr_preview.as_deref())
            .or(trace.stdout_preview.as_deref())
            .map(|d| summarize_activity_text(d, 160))
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| {
                if trace.duration_ms > 0 {
                    format!("{} · {}ms", trace.node_kind, trace.duration_ms)
                } else {
                    trace.node_kind.clone()
                }
            });
        let step_title = if trace.node_id.trim().is_empty() {
            trace.node_kind.clone()
        } else {
            trace.node_id.clone()
        };
        let _ = store.record(RecordBotActivityInput {
            bot_id: bot_id.to_string(),
            kind: if step_status == BotActivityStatus::Paused {
                BotActivityKind::Checkpoint
            } else {
                BotActivityKind::Workflow
            },
            title: step_title,
            detail: step_detail,
            status: step_status,
            source_ref: Some(workflow_id.to_string()),
            topic_id: Some(topic_id.clone()),
            created_at_ms: Some(trace.finished_at_ms.max(trace.started_at_ms)),
        });
    }
}

/// Copies user attachments into `<workspace_root>/attachments/chat_<chat_id>/turn_<turn_seq>_<idx>/<safe_name>`
/// so every Hermes tool respects strict `SecurityEngine` workspace confinement without path bypasses.
pub fn stage_local_attachments_for_workspace(
    workspace_root: &Path,
    chat_id: u64,
    turn_seq: u64,
    attachments: &[LocalTurnAttachment],
) -> Vec<StagedWorkspaceAttachment> {
    if attachments.is_empty() {
        return Vec::new();
    }
    let mut staged = Vec::with_capacity(attachments.len());
    for (idx, att) in attachments.iter().enumerate() {
        if !att.local_path.is_file() {
            continue;
        }
        let src_len = fs::metadata(&att.local_path)
            .map(|m| m.len())
            .unwrap_or(att.size_bytes);
        if src_len == 0 || src_len > MAX_STAGED_ATTACHMENT_BYTES {
            continue;
        }
        let safe_name = sanitize_attachment_filename(&att.file_name);
        let rel_dir = format!("attachments/chat_{chat_id}/turn_{turn_seq}_{idx}");
        let dest_dir = workspace_root.join(&rel_dir);
        if fs::create_dir_all(&dest_dir).is_err() {
            continue;
        }
        let dest_path = dest_dir.join(&safe_name);
        if fs::copy(&att.local_path, &dest_path).is_err() {
            continue;
        }
        let canonical_dest = fs::canonicalize(&dest_path).unwrap_or(dest_path);
        let copied_bytes = fs::metadata(&canonical_dest)
            .map(|m| m.len())
            .unwrap_or(src_len);
        staged.push(StagedWorkspaceAttachment {
            file_name: safe_name.clone(),
            relative_path: format!("{rel_dir}/{safe_name}"),
            workspace_path: canonical_dest,
            mime_type: att.mime_type.clone(),
            size_bytes: copied_bytes,
            kind: att.kind,
            file_id: att.file_id.clone(),
            duration_secs: att.duration_secs,
            transcript: att
                .transcript
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        });
    }
    staged
}

/// Produces a kind-accurate default user prompt when files/media/voice are sent without text caption.
pub fn default_attachment_prompt(attachments: &[LocalTurnAttachment], is_zh: bool) -> String {
    if attachments.is_empty() {
        return if is_zh {
            "请查看并回复我刚刚发送的内容。".to_string()
        } else {
            "Please inspect and respond to what I just sent.".to_string()
        };
    }
    let all_voice = attachments.iter().all(|a| a.kind == "voice");
    let all_audio = attachments.iter().all(|a| a.kind == "audio");
    let all_photo = attachments.iter().all(|a| a.kind == "photo");
    let all_video = attachments.iter().all(|a| a.kind == "video");
    if all_voice {
        let transcripts: Vec<String> = attachments
            .iter()
            .filter_map(|a| {
                a.transcript
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|t| {
                        let dur = a.duration_secs.filter(|&d| d > 0).unwrap_or(1);
                        if is_zh {
                            format!("[语音消息 ({dur}s) · 自动转写内容]\n{t}")
                        } else {
                            format!("[Voice message ({dur}s) · Transcript]\n{t}")
                        }
                    })
            })
            .collect();
        if !transcripts.is_empty() {
            return transcripts.join("\n\n");
        }
        if is_zh {
            "请先使用 speech_to_text 工具转写我刚刚发送的语音消息，然后直接根据语音内容回复我。"
                .to_string()
        } else {
            "Please transcribe the voice message I just sent using the speech_to_text tool, then respond directly to what I said."
                .to_string()
        }
    } else if all_audio {
        if is_zh {
            "请查看或转写我刚刚发送的音频文件并回复我。".to_string()
        } else {
            "Please inspect or transcribe the audio file(s) I just sent and respond.".to_string()
        }
    } else if all_photo {
        if is_zh {
            "请查看并分析我刚刚发送的图片。".to_string()
        } else {
            "Please inspect and respond to the image(s) I just sent.".to_string()
        }
    } else if all_video {
        if is_zh {
            "请查看并分析我刚刚发送的视频文件。".to_string()
        } else {
            "Please inspect and respond to the video file(s) I just sent.".to_string()
        }
    } else if is_zh {
        "请查看并分析我刚刚发送的文件附件。".to_string()
    } else {
        "Please inspect and respond to the file attachment(s) I just sent.".to_string()
    }
}

/// Appends a structured workspace attachment manifest to the user prompt so the LLM knows the exact
/// workspace paths, file types, sizes, and appropriate tools (`read_file`, `terminal`, `speech_to_text`).
pub fn format_prompt_with_staged_attachments(
    user_prompt: &str,
    staged: &[StagedWorkspaceAttachment],
    is_zh: bool,
) -> String {
    if staged.is_empty() {
        return user_prompt.to_string();
    }
    let mut block = String::new();
    block.push_str("\n\n[User Attached Files — Saved in Your Workspace]\n");
    let mut has_untranscribed_voice_or_audio = false;
    let mut has_transcribed_voice = false;
    let mut has_non_photo = false;
    for (idx, att) in staged.iter().enumerate() {
        let has_transcript = att
            .transcript
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if matches!(att.kind, "voice" | "audio") {
            if has_transcript {
                has_transcribed_voice = true;
            } else {
                has_untranscribed_voice_or_audio = true;
            }
        }
        if att.kind != "photo" {
            has_non_photo = true;
        }
        let size_str = format_attachment_size_human(att.size_bytes);
        let dur_str = att
            .duration_secs
            .filter(|&d| d > 0)
            .map(|d| format!(", duration={d}s"))
            .unwrap_or_default();
        let fid_str = att
            .file_id
            .as_deref()
            .filter(|f| !f.is_empty())
            .map(|f| format!(", file_id={f}"))
            .unwrap_or_default();
        block.push_str(&format!(
            "{}. name=\"{}\" | kind={} | mime={} | size={} ({} bytes){}{}\n   workspace_relative_path: {}\n   workspace_absolute_path: {}\n",
            idx + 1,
            att.file_name,
            att.kind,
            att.mime_type,
            size_str,
            att.size_bytes,
            dur_str,
            fid_str,
            att.relative_path,
            att.workspace_path.display()
        ));
    }
    if has_transcribed_voice {
        if is_zh {
            block.push_str(
                "提示：用户发送的语音消息已完成自动语音转写并包含在上方消息正文中。请直接根据转写内容理解并回复用户，无需再让用户重复打字；原始音频已保存到上述工作区路径供需要时核对。\n",
            );
        } else {
            block.push_str(
                "Note: The user's voice message has already been transcribed above. Reply directly to the transcribed content; the raw audio file is also saved at the workspace path above if needed.\n",
            );
        }
    }
    if has_untranscribed_voice_or_audio {
        if is_zh {
            block.push_str(
                "提示：用户发送了语音/音频附件，文件已保存到上述工作区路径。请调用 `speech_to_text` 工具并传入 `audio_path`（使用上述路径）和 `language: \"auto\"` 进行转写，然后根据转写结果直接回复用户。\n",
            );
        } else {
            block.push_str(
                "Note: The user sent voice/audio attachment(s) already saved at the workspace path(s) above. Call `speech_to_text` with `audio_path` set to the staged path and `language: \"auto\"` to transcribe, then reply directly to the transcribed content.\n",
            );
        }
    }
    if has_non_photo {
        if is_zh {
            block.push_str(
                "提示：上述附件已真实保存到你的工作区内，可直接通过 `read_file`、`search_files`、`terminal` 或 `execute_code` 读取或解压检查（例如对 .zip 压缩包可列出/读取内部文件）。\n",
            );
        } else {
            block.push_str(
                "Note: The attached file(s) above are already saved inside your workspace. You can directly inspect, read, or unpack them using `read_file`, `search_files`, `terminal`, or `execute_code`.\n",
            );
        }
    }
    format!("{}{}", user_prompt.trim_end(), block)
}

/// Key isolating active 1:1 local Fabushi bot turns by `(chat_id, thread_id)`:
/// `None` represents the chat's Main Chat; `Some(tid)` represents an isolated Side Chat (`旁聊`).
pub type LocalTurnKey = (u64, Option<String>);

/// Builds the canonical Hermes session ID for a 1:1 local Fabushi bot chat or Side Chat (`旁聊`).
/// Main Chat retains `local_chat_{chat_id}_bot_{bot_user_id}` for 100% backward compatibility,
/// while Side Chats receive a completely isolated `local_chat_{chat_id}_bot_{bot_user_id}_thread_{tid}` session.
pub fn local_fabushi_session_id(
    chat_id: u64,
    bot_user_id: i64,
    thread_id: Option<&str>,
) -> String {
    match thread_id.map(str::trim).filter(|t| !t.is_empty()) {
        Some(tid) => format!("local_chat_{chat_id}_bot_{bot_user_id}_thread_{tid}"),
        None => format!("local_chat_{chat_id}_bot_{bot_user_id}"),
    }
}

/// Extracts the Side Chat `thread_id` from a canonical local Fabushi session ID, if present.
pub fn extract_thread_id_from_local_session_id(session_id: &str) -> Option<String> {
    let trimmed = session_id.trim();
    if !trimmed.starts_with("local_chat_") {
        return None;
    }
    let (_, suffix) = trimmed.rsplit_once("_thread_")?;
    let tid = suffix.trim();
    (!tid.is_empty()).then(|| tid.to_string())
}

/// Hydrates persisted Side Chat (`旁聊`) tabs, active selection, and per-thread messages from
/// SQLite `LocalStore` into `ConversationStage` when `chat_id` does not yet have in-memory
/// side-chat state.
///
/// Returns all hydrated `MessageItemModel`s so callers can advance `bot_browser.next_local_msg_id`
/// above every persisted side-chat local ID across restarts.
///
/// CRITICAL INVARIANT: When `st.active_chat_id == Some(chat_id)` and `active_thread_id`
/// transitions from `None` (Main Chat) to `Some(active_tid)`, we MUST preserve `st.messages`
/// into `st.chat_histories[chat_id]` and immediately swap `st.messages` to the hydrated side
/// chat's messages BEFORE any subsequent `st.set_chat(chat_id, ...)` call — otherwise
/// `set_chat` would save Main Chat's `st.messages` back into `st.thread_messages[(chat_id, active_tid)]`,
/// overwriting and losing the Side Chat's messages after restart!
pub fn hydrate_persisted_side_chats_from_store(
    local_store: &fabushi_client::cache::LocalStore,
    chat_id: u64,
    st: &mut crate::views::conversation_stage::ConversationStage,
) -> Vec<MessageItemModel> {
    if chat_id == 0 {
        return Vec::new();
    }
    let persisted_threads = local_store.get_side_chat_threads(chat_id);
    let persisted_msgs_by_thread = local_store.get_all_side_chat_messages_for_chat(chat_id);
    if persisted_threads.is_empty() && persisted_msgs_by_thread.is_empty() {
        return Vec::new();
    }

    let mut all_hydrated_models: Vec<MessageItemModel> = Vec::new();
    for (tid, rows) in persisted_msgs_by_thread {
        let mut decoded: Vec<MessageItemModel> = Vec::with_capacity(rows.len());
        for row in rows {
            if let Ok(model) = serde_json::from_str::<MessageItemModel>(&row.payload_json) {
                if model.id > 0 && !model.is_local_only() {
                    st.side_chat_server_msg_owners
                        .insert((chat_id, model.id), tid.clone());
                }
                decoded.push(model);
            }
        }
        all_hydrated_models.extend(decoded.iter().cloned());
        match st.thread_messages.entry((chat_id, tid)) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(decoded);
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                if o.get().is_empty() && !decoded.is_empty() {
                    o.insert(decoded);
                }
            }
        }
    }

    let has_in_memory_tabs = if st.active_chat_id == Some(chat_id) {
        !st.thread_tabs.is_empty()
    } else {
        st.chat_thread_tabs
            .get(&chat_id)
            .is_some_and(|tabs| !tabs.is_empty())
    };
    if !has_in_memory_tabs && !persisted_threads.is_empty() {
        let tabs: Vec<(String, String)> = persisted_threads
            .iter()
            .map(|t| (t.thread_id.clone(), t.title.clone()))
            .collect();
        let active_tid = persisted_threads
            .iter()
            .find(|t| t.is_active)
            .map(|t| t.thread_id.clone());
        st.chat_thread_tabs.insert(chat_id, tabs.clone());
        if let Some(ref tid) = active_tid {
            st.chat_active_thread_ids.insert(chat_id, tid.clone());
        } else {
            st.chat_active_thread_ids.remove(&chat_id);
        }
        if st.active_chat_id == Some(chat_id) {
            st.thread_tabs = tabs;
            st.thread_tab_seq = st
                .thread_tabs
                .iter()
                .filter_map(|(tid, _)| tid.strip_prefix("thread-")?.parse::<u64>().ok())
                .max()
                .unwrap_or(st.thread_tab_seq);
            if st.active_thread_id.is_none() && !st.draft_side_chat {
                if let Some(tid) = active_tid {
                    if !st.messages.is_empty() {
                        let existing_main_empty = st
                            .chat_histories
                            .get(&chat_id)
                            .is_none_or(|h| h.is_empty());
                        if existing_main_empty {
                            st.chat_histories.insert(chat_id, st.messages.clone());
                        }
                    }
                    st.active_thread_id = Some(tid.clone());
                    st.messages = st
                        .thread_messages
                        .get(&(chat_id, tid))
                        .cloned()
                        .unwrap_or_default();
                    st.is_loading_history = false;
                    st.row_height_cache.mark_dirty();
                    st.scroll_to_bottom();
                }
            }
        }
    }

    st.mark_hydrated_browser_cards(&all_hydrated_models);
    all_hydrated_models
}

/// AppShell-owned state tracking the local `BotBrowserOrchestrator`, in-process `FabushiBotHost`,
/// client-side E2EE `UnlockedUserVaultKey`, Device Trust Ring state, and `card_id -> (chat_id, local_msg_id)`.
pub struct ShellBotBrowserState {
    pub orchestrator: Option<Arc<BotBrowserOrchestrator>>,
    pub cef_host: Option<Arc<bot_browser::engine::CefEngineHost>>,
    pub browser_registry: Arc<BrowserSessionRegistry>,
    pub local_fabushi: Option<Arc<FabushiBotHost>>,
    pub shared_local_fabushi: Arc<SyncRwLock<Option<Arc<FabushiBotHost>>>>,
    pub shared_mcp_registry: Arc<std::sync::RwLock<McpRegistry>>,
    pub unlocked_vault_key: Option<Arc<UnlockedUserVaultKey>>,
    pub vault_sync_revision: i64,
    pub vault_locked_needs_passphrase: bool,
    pub last_recovery_key_notice: Option<Zeroizing<String>>,
    pub vault_custody_status: VaultCustodyStatus,
    pub vault_keychain_saved: bool,
    pub vault_last_sync_at_ms: Option<i64>,
    pub vault_last_sync_count: usize,
    pub vault_custody_status_note: Option<String>,
    pub first_creation_banner_open: bool,
    pub pending_device_sync: Option<PendingDeviceSyncSession>,
    pub device_sync_poll_generation: u64,
    pub pending_device_approvals: Vec<PendingDeviceSyncRow>,
    pub cached_credential_metas: Vec<CredentialMeta>,
    pub active_browser_sessions: HashMap<String, String>,
    pub card_locations: HashMap<String, (u64, u64)>,
    pub next_local_msg_id: u64,
    pub listener_generation: u64,
    pub hydrated_subscriptions_fingerprint: Option<String>,
    pub vault_bootstrap_generation: u64,
    pub active_vault_user_id: Option<u64>,
    pub ime_preedit_input_gen: Option<u64>,
    pub last_rendered_cdp_surface_focused: bool,
    pub browser_detected_sources: Vec<bot_browser::engine::DetectedBrowserSource>,
    pub browser_cookie_count: Option<usize>,
    pub browser_settings_notice: Option<(bool, String)>,
    pub browser_settings_busy: Option<String>,
    pub browser_poll_generation: u64,
    pub fingerprint_profile_manager: Option<Arc<bot_browser::FingerprintProfileManager>>,
    pub fingerprint_open_inflight: bool,
    pub fingerprint_open_generation: u64,
    pub proxy_bridge_manager: Arc<bot_browser::ProxyBridgeManager>,
    pub cef_host_pool: Option<Arc<bot_browser::CefEngineHostPool>>,
    pub default_fingerprint_profile_id: Option<String>,
    pub group_orchestrator: super::shell_group_orchestrator::ShellGroupOrchestratorState,
    /// Active 1:1 local Fabushi bot turn handles keyed by `(chat_id, thread_id)` for immediate
    /// cancellation and wake-up coalescing without Side Chats colliding with Main Chat.
    pub active_local_turns:
        Arc<parking_lot::Mutex<HashMap<LocalTurnKey, (u64, tokio::task::JoinHandle<()>)>>>,
    /// Hermes session ID for each active `(chat_id, thread_id)` local turn so stop/supersede
    /// always cancels the in-flight `HermesEngine` session immediately.
    pub active_local_turn_sessions:
        Arc<parking_lot::Mutex<HashMap<LocalTurnKey, (u64, String)>>>,
    /// Active persisted activity topic `(turn_seq, bot_id, topic_id)` per `(chat_id, thread_id)`
    /// so stop/supersede/stream-drop immediately settles `bot_activity_topics` out of `running`.
    pub active_local_turn_topics:
        Arc<parking_lot::Mutex<HashMap<LocalTurnKey, (u64, String, String)>>>,
    /// Links active `WatchRuntime` `watch_id` -> `(bot_id, topic_id, chat_id)` so wake-ups resume
    /// the original parent topic and watch cancellations/timeouts finalize it cleanly.
    pub watch_activity_topics: HashMap<String, (String, String, u64)>,
    /// Latest synchronously-assigned local turn sequence per `(chat_id, thread_id)` so superseded
    /// turn event consumers stop immediately without posting stale bubbles or clearing UI busy state.
    pub latest_turn_seq_by_chat: Arc<parking_lot::Mutex<HashMap<LocalTurnKey, u64>>>,
    pub local_turn_seq: u64,
    /// Live snapshots of background watched tasks rendered in the Antigravity-style bottom
    /// `"N tasks running"` bar/popover and right-side `Background Task Output` viewer.
    pub background_watch_tasks: Vec<BackgroundWatchTask>,
    /// Coalesced reactive wake-up events queued while a bot turn is already executing on `chat_id`.
    pub pending_watch_wakeups: HashMap<u64, VecDeque<WakeupEvent>>,
    /// Coalesced browser takeover continuation turn queued when the user completes takeover
    /// while a non-blocking turn on `(chat_id, thread_id)` is still wrapping up.
    pub pending_takeover_resumes: HashMap<LocalTurnKey, PendingBrowserTakeoverResume>,
    /// Per-chat consecutive automatic wake-up counter (reset on every user message; capped at 12).
    pub consecutive_auto_wakeups: HashMap<u64, u32>,
    /// Whether the floating `"Background Tasks"` popover above the composer is currently expanded.
    pub tasks_popover_open: bool,
    /// Currently focused task ID inside the right-side `SidePanelPaneKind::Tasks` output pane.
    pub selected_background_task_id: Option<String>,
    /// Live authenticated cloud session handle shared with desktop MCP tool handlers so tool
    /// closures never hold stale session tokens or client epochs after reconnect/update.
    pub shared_marketplace_call_ctx:
        Arc<std::sync::RwLock<Option<super::shell_marketplace::DesktopMarketplaceCallContext>>>,
    /// Tracks connector `app_id`s already silently probed during the current login session so
    /// startup/post-update token refresh runs once per session without spamming `/probe`.
    pub startup_probed_connectors: std::collections::HashSet<String>,
    /// Generation guard for the periodic desktop GitHub OAuth / CLI auth keep-alive sync task.
    pub github_keepalive_generation: u64,
    /// Whether the periodic desktop GitHub keep-alive sync task is active for this login session.
    pub github_keepalive_running: bool,
    /// Generation guard for the `WatchRuntime` broadcast event subscription loop.
    pub watch_listener_generation: u64,
    /// Active browser session IDs driven by the Fabushi browser subagent (used to converge
    /// legacy ClickCaptcha/QrLogin cards into unified right-side live browser takeover).
    pub active_browser_subagent_sessions: std::collections::HashSet<String>,
    /// Live collapsible subagent activity cards keyed by `subagent_session_id`.
    pub subagent_activity_cards:
        HashMap<String, crate::views::stage::cards::BrowserSubagentActivityCard>,
    /// Pending first-visit domain approval cards keyed by `approval_id` for idempotent dedup.
    pub pending_domain_approvals:
        HashMap<String, crate::views::stage::cards::BrowserDomainApprovalCard>,
    /// Structured takeover reasons keyed by `browser_session_id`.
    pub active_takeover_reasons: HashMap<String, bot_browser::TakeoverReason>,
    /// Owning `(chat_id, thread_id)` keyed by `browser_session_id` so Side Chat browser takeovers
    /// and domain approvals render inside the originating Side Chat instead of Main Chat.
    pub browser_session_threads: HashMap<String, (u64, Option<String>)>,
    /// Owning Side Chat `thread_id` (if any) keyed by `card_id`.
    pub card_threads: HashMap<String, Option<String>>,
    /// Generation guard for the `OriginAllowAlwaysCallback` persistence channel listener.
    pub allow_always_listener_generation: u64,
    /// Local Chrome Extension loopback bridge, hub, and Number-Matching sign-in linkage.
    pub extension_bridge: super::shell_extension_bridge::ShellExtensionBridgeState,
    /// Cached macOS window `NSView` address for attaching native `WKWebView` bot tabs on demand.
    pub macos_host_ns_view: Option<usize>,
    /// Generation guard for the macOS `NativeBrowserBackendFactory` main-thread listener.
    pub native_wkwebview_factory_generation: u64,
    /// Live human + owned-bot identity snapshot shared with `DesktopPlatformImBridge` so local
    /// bots publish to Fabushi Community under their own verified `b:{bot_user_id}` actor.
    pub platform_im_identities:
        Arc<parking_lot::RwLock<super::desktop_platform_im_bridge::DesktopCommunityIdentitySnapshot>>,
    /// Generation guard for the `DesktopPlatformImBridge` -> `AppShell` community event listener.
    pub platform_im_event_listener_generation: u64,
    /// Generation guard for the `FabushiFeedService::subscribe_events()` silent UI refresh loop.
    pub feed_event_listener_generation: u64,
    /// Whether the `FabushiFeedService` broadcast listener task is currently active for this session.
    pub feed_event_listener_running: bool,
    /// Generation guard for the `FabushiProactiveService::subscribe()` event delivery loop.
    pub proactive_event_listener_generation: u64,
    /// Whether the `FabushiProactiveService` broadcast listener task is currently active.
    pub proactive_event_listener_running: bool,
    /// Live composite desktop feed driver unifying local providers with fail-closed server fallback.
    pub desktop_feed_driver: Option<Arc<super::desktop_feed_driver::DesktopCompositeFeedDriver>>,
    /// Shared Desktop MiniApp Studio & Official Local AI Review host bridge attached to `local_fabushi`.
    pub miniapp_studio_bridge:
        Option<Arc<super::desktop_miniapp_studio_bridge::DesktopMiniAppStudioBridge>>,
    /// Generation guard for the `DesktopMiniAppStudioBridge` -> `AppShell` UI event listener.
    pub miniapp_studio_event_listener_generation: u64,
    /// Active human confirmation request awaiting explicit user click before local AI review quota spend.
    pub miniapp_studio_pending_consent:
        Option<super::desktop_miniapp_studio_bridge::PendingMiniAppReviewConsent>,
    /// Bounded stream of recent Official Local AI Review progress events (`(draft_id, event)`).
    pub miniapp_studio_recent_progress: Vec<(String, fabushi_harness::apps::ReviewProgressEvent)>,
    /// Most recent successful Official App Store publish response (for UI confirmation/deep-link card).
    pub miniapp_studio_last_published:
        Option<fabushi_proto::miniapp_submission_contracts::SubmitStoreAppResponse>,
    /// Set to `true` whenever a Bot or modal mutates submissions so "我的发布" refreshes cleanly.
    pub miniapp_studio_submissions_dirty: bool,
    /// Active in-chat MiniApp Official AI Review authorization cards keyed by `draft_id` -> `(chat_id, card)`.
    pub miniapp_review_cards:
        HashMap<String, (u64, crate::views::stage::cards::MiniAppReviewAuthCard)>,
    /// Local in-process pending tool approval requests keyed by `chat_id` so `ToolPermissionDock`
    /// renders immediately for local `FabushiBotHost` turns and survives chat switches.
    pub pending_tool_approvals_by_chat:
        HashMap<u64, Vec<crate::components::tool_permission_dock::PendingToolApproval>>,
    /// Metadata for local pending tool approvals (`approval_id -> (chat_id, thread_id, bot_user_id, session_id)`).
    pub pending_tool_approval_meta: HashMap<String, (u64, Option<String>, i64, String)>,
    /// True while async local `FabushiBotHost` / vault bootstrap is still running for the active login.
    pub local_bootstrap_in_progress: bool,
    /// True while startup local AI subscription discovery/hydration is still in flight.
    pub local_subscriptions_bootstrap_in_progress: bool,
    /// Active cloud vault key-wrapping algorithm (`account_key_v1`, `split_key_v2`, `device_keychain_v2`).
    pub vault_kdf_alg: Option<String>,
    /// True while a bidirectional browser cloud sync pass is running (single-flight guard).
    pub browser_sync_in_flight: bool,
    /// Set if another mutation arrived while a sync pass was in flight so a follow-up pass runs.
    pub browser_sync_rerun_needed: bool,
    /// Coalescing debounce generation for event-driven browser sync triggers.
    pub browser_sync_debounce_generation: u64,
    /// Generation guard for the periodic 120s background browser sync loop.
    pub browser_sync_loop_generation: u64,
    /// Most recent browser cloud sync error (cleared on next successful sync).
    pub browser_sync_last_error: Option<String>,
    /// Human-readable summary of the most recent browser sync pass.
    pub browser_sync_last_summary: Option<String>,
    /// SHA-256 content fingerprints per synced browser category to skip unchanged uploads.
    pub browser_sync_fingerprints: HashMap<String, String>,
    /// Epoch ms watermark set when user runs "Clear All Browsing Data" so remote sessions clear too.
    pub browser_session_cleared_before_ms: i64,
    /// Cached counts of synced browser items for the Settings > Browser status card.
    pub browser_synced_cookies_count: usize,
    pub browser_synced_history_count: usize,
    pub browser_synced_bookmarks_count: usize,
    pub browser_synced_tabs_count: usize,
    pub browser_synced_fingerprint_profiles_count: usize,
    pub browser_synced_fingerprint_cookies_count: usize,
    /// Guard set while applying pulled cloud settings so applying remote state does not bounce back.
    pub suppress_browser_sync_schedule: bool,
    /// Epoch ms of last window-activation browser sync trigger (throttled to >=30s).
    pub last_window_sync_at_ms: i64,
    /// Generation guard for the background session keep-alive auto-refresh loop.
    pub keepalive_loop_generation: u64,
    /// Single-flight guard while a background or manual session keep-alive pass is running.
    pub keepalive_in_flight: bool,
    /// Live snapshot of tracked website login sessions for Settings > Browser Keep-Alive UI.
    pub keepalive_sites: Vec<bot_browser::session_keepalive::KeepAliveSiteState>,
}

impl Default for ShellBotBrowserState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellBotBrowserState {
    pub fn new() -> Self {
        Self {
            orchestrator: None,
            cef_host: None,
            browser_registry: Arc::new(BrowserSessionRegistry::new()),
            local_fabushi: None,
            shared_local_fabushi: Arc::new(SyncRwLock::new(None)),
            shared_mcp_registry: Arc::new(std::sync::RwLock::new(McpRegistry::new())),
            unlocked_vault_key: None,
            vault_sync_revision: 0,
            vault_locked_needs_passphrase: false,
            last_recovery_key_notice: None,
            vault_custody_status: VaultCustodyStatus::LockedOrUninitialized,
            vault_keychain_saved: false,
            vault_last_sync_at_ms: None,
            vault_last_sync_count: 0,
            vault_custody_status_note: None,
            first_creation_banner_open: false,
            pending_device_sync: None,
            device_sync_poll_generation: 0,
            pending_device_approvals: Vec::new(),
            cached_credential_metas: Vec::new(),
            active_browser_sessions: HashMap::new(),
            card_locations: HashMap::new(),
            next_local_msg_id: BOT_ASSIST_LOCAL_MSG_ID_BASE + 1,
            listener_generation: 0,
            hydrated_subscriptions_fingerprint: None,
            vault_bootstrap_generation: 0,
            active_vault_user_id: None,
            ime_preedit_input_gen: None,
            last_rendered_cdp_surface_focused: false,
            browser_detected_sources: Vec::new(),
            browser_cookie_count: None,
            browser_settings_notice: None,
            browser_settings_busy: None,
            browser_poll_generation: 0,
            fingerprint_profile_manager: None,
            fingerprint_open_inflight: false,
            fingerprint_open_generation: 0,
            proxy_bridge_manager: Arc::new(bot_browser::ProxyBridgeManager::new()),
            cef_host_pool: None,
            default_fingerprint_profile_id: None,
            group_orchestrator:
                super::shell_group_orchestrator::ShellGroupOrchestratorState::default(),
            active_local_turns: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            active_local_turn_sessions: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            active_local_turn_topics: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            watch_activity_topics: HashMap::new(),
            latest_turn_seq_by_chat: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            local_turn_seq: 0,
            background_watch_tasks: Vec::new(),
            pending_watch_wakeups: HashMap::new(),
            pending_takeover_resumes: HashMap::new(),
            consecutive_auto_wakeups: HashMap::new(),
            tasks_popover_open: false,
            selected_background_task_id: None,
            shared_marketplace_call_ctx: Arc::new(std::sync::RwLock::new(None)),
            startup_probed_connectors: std::collections::HashSet::new(),
            github_keepalive_generation: 0,
            github_keepalive_running: false,
            watch_listener_generation: 0,
            active_browser_subagent_sessions: std::collections::HashSet::new(),
            subagent_activity_cards: HashMap::new(),
            pending_domain_approvals: HashMap::new(),
            active_takeover_reasons: HashMap::new(),
            browser_session_threads: HashMap::new(),
            card_threads: HashMap::new(),
            allow_always_listener_generation: 0,
            extension_bridge:
                super::shell_extension_bridge::ShellExtensionBridgeState::new(),
            macos_host_ns_view: None,
            native_wkwebview_factory_generation: 0,
            platform_im_identities: Arc::new(parking_lot::RwLock::new(
                super::desktop_platform_im_bridge::DesktopCommunityIdentitySnapshot::default(),
            )),
            platform_im_event_listener_generation: 0,
            feed_event_listener_generation: 0,
            feed_event_listener_running: false,
            proactive_event_listener_generation: 0,
            proactive_event_listener_running: false,
            desktop_feed_driver: None,
            miniapp_studio_bridge: None,
            miniapp_studio_event_listener_generation: 0,
            miniapp_studio_pending_consent: None,
            miniapp_studio_recent_progress: Vec::new(),
            miniapp_studio_last_published: None,
            miniapp_studio_submissions_dirty: false,
            miniapp_review_cards: HashMap::new(),
            pending_tool_approvals_by_chat: HashMap::new(),
            pending_tool_approval_meta: HashMap::new(),
            local_bootstrap_in_progress: false,
            local_subscriptions_bootstrap_in_progress: false,
            vault_kdf_alg: None,
            browser_sync_in_flight: false,
            browser_sync_rerun_needed: false,
            browser_sync_debounce_generation: 0,
            browser_sync_loop_generation: 0,
            browser_sync_last_error: None,
            browser_sync_last_summary: None,
            browser_sync_fingerprints: HashMap::new(),
            browser_session_cleared_before_ms: 0,
            browser_synced_cookies_count: 0,
            browser_synced_history_count: 0,
            browser_synced_bookmarks_count: 0,
            browser_synced_tabs_count: 0,
            browser_synced_fingerprint_profiles_count: 0,
            browser_synced_fingerprint_cookies_count: 0,
            suppress_browser_sync_schedule: false,
            last_window_sync_at_ms: 0,
            keepalive_loop_generation: 0,
            keepalive_in_flight: false,
            keepalive_sites: Vec::new(),
        }
    }

    pub fn reset_on_logout(&mut self) {
        self.latest_turn_seq_by_chat.lock().clear();
        self.active_local_turn_sessions.lock().clear();
        self.active_local_turn_topics.lock().clear();
        self.watch_activity_topics.clear();
        for (_, (_, handle)) in self.active_local_turns.lock().drain() {
            handle.abort();
        }
        if let Some(ref host) = self.local_fabushi {
            let _ = host.watch_runtime().cancel_all_watches_sync();
        }
        self.orchestrator = None;
        if let Some(host) = self.cef_host.take() {
            host.shutdown();
        }
        if let Some(pool) = self.cef_host_pool.take() {
            pool.shutdown_all();
        }
        self.fingerprint_profile_manager = None;
        self.fingerprint_open_inflight = false;
        self.fingerprint_open_generation = self.fingerprint_open_generation.wrapping_add(1);
        self.default_fingerprint_profile_id = None;
        self.proxy_bridge_manager.stop_all();
        self.browser_registry = Arc::new(BrowserSessionRegistry::new());
        self.native_wkwebview_factory_generation =
            self.native_wkwebview_factory_generation.wrapping_add(1);
        self.platform_im_identities.write().clear();
        self.platform_im_event_listener_generation =
            self.platform_im_event_listener_generation.wrapping_add(1);
        self.feed_event_listener_generation =
            self.feed_event_listener_generation.wrapping_add(1);
        self.feed_event_listener_running = false;
        self.proactive_event_listener_generation =
            self.proactive_event_listener_generation.wrapping_add(1);
        self.proactive_event_listener_running = false;
        self.desktop_feed_driver = None;
        if let Some(pending) = self.miniapp_studio_pending_consent.take() {
            pending.resolve(false);
        }
        self.miniapp_studio_bridge = None;
        self.miniapp_studio_event_listener_generation =
            self.miniapp_studio_event_listener_generation.wrapping_add(1);
        self.miniapp_studio_recent_progress.clear();
        self.miniapp_studio_last_published = None;
        self.miniapp_studio_submissions_dirty = false;
        self.miniapp_review_cards.clear();
        self.pending_tool_approvals_by_chat.clear();
        self.pending_tool_approval_meta.clear();
        self.local_bootstrap_in_progress = false;
        self.local_subscriptions_bootstrap_in_progress = false;
        self.vault_kdf_alg = None;
        self.browser_sync_in_flight = false;
        self.browser_sync_rerun_needed = false;
        self.browser_sync_debounce_generation =
            self.browser_sync_debounce_generation.wrapping_add(1);
        self.browser_sync_loop_generation = self.browser_sync_loop_generation.wrapping_add(1);
        self.browser_sync_last_error = None;
        self.browser_sync_last_summary = None;
        self.browser_sync_fingerprints.clear();
        self.browser_session_cleared_before_ms = 0;
        self.browser_synced_cookies_count = 0;
        self.browser_synced_history_count = 0;
        self.browser_synced_bookmarks_count = 0;
        self.browser_synced_tabs_count = 0;
        self.browser_synced_fingerprint_profiles_count = 0;
        self.browser_synced_fingerprint_cookies_count = 0;
        self.suppress_browser_sync_schedule = false;
        self.last_window_sync_at_ms = 0;
        self.keepalive_loop_generation = self.keepalive_loop_generation.wrapping_add(1);
        self.keepalive_in_flight = false;
        self.keepalive_sites.clear();
        self.local_fabushi = None;
        *self.shared_local_fabushi.write() = None;
        if let Ok(mut reg) = self.shared_mcp_registry.write() {
            reg.clear_tools_and_integrations();
        }
        if let Ok(mut ctx_guard) = self.shared_marketplace_call_ctx.write() {
            *ctx_guard = None;
        }
        self.startup_probed_connectors.clear();
        self.github_keepalive_generation = self.github_keepalive_generation.wrapping_add(1);
        self.github_keepalive_running = false;
        if let Some(tool_dir) = fabushi_harness::brand::BrandConfigPaths::detect()
            .map(|p| p.primary_file_for_write("tools"))
        {
            fabushi_core::shell_env::clear_github_cli_auth_files(&tool_dir);
        } else {
            fabushi_core::shell_env::set_github_cli_auth(None);
        }
        self.unlocked_vault_key = None;
        self.vault_sync_revision = 0;
        self.vault_locked_needs_passphrase = false;
        if let Some(ref mut ek) = self.last_recovery_key_notice {
            ek.zeroize();
        }
        self.last_recovery_key_notice = None;
        self.vault_custody_status = VaultCustodyStatus::LockedOrUninitialized;
        self.vault_keychain_saved = false;
        self.vault_last_sync_at_ms = None;
        self.vault_last_sync_count = 0;
        self.vault_custody_status_note = None;
        self.first_creation_banner_open = false;
        self.pending_device_sync = None;
        self.device_sync_poll_generation = self.device_sync_poll_generation.wrapping_add(1);
        self.pending_device_approvals.clear();
        self.cached_credential_metas.clear();
        self.active_browser_sessions.clear();
        self.card_locations.clear();
        self.next_local_msg_id = BOT_ASSIST_LOCAL_MSG_ID_BASE + 1;
        self.listener_generation = self.listener_generation.wrapping_add(1);
        self.hydrated_subscriptions_fingerprint = None;
        self.vault_bootstrap_generation = self.vault_bootstrap_generation.wrapping_add(1);
        self.active_vault_user_id = None;
        self.ime_preedit_input_gen = None;
        self.last_rendered_cdp_surface_focused = false;
        self.browser_cookie_count = None;
        self.browser_settings_notice = None;
        self.browser_settings_busy = None;
        self.browser_poll_generation = self.browser_poll_generation.wrapping_add(1);
        self.group_orchestrator.reset_on_logout();
        self.local_turn_seq = self.local_turn_seq.wrapping_add(1);
        self.background_watch_tasks.clear();
        self.pending_watch_wakeups.clear();
        self.pending_takeover_resumes.clear();
        self.consecutive_auto_wakeups.clear();
        self.tasks_popover_open = false;
        self.selected_background_task_id = None;
        self.watch_listener_generation = self.watch_listener_generation.wrapping_add(1);
        self.active_browser_subagent_sessions.clear();
        self.subagent_activity_cards.clear();
        self.pending_domain_approvals.clear();
        self.active_takeover_reasons.clear();
        self.browser_session_threads.clear();
        self.card_threads.clear();
        self.allow_always_listener_generation =
            self.allow_always_listener_generation.wrapping_add(1);
        self.extension_bridge.reset_on_logout(None);
    }

    /// Returns the deterministic local message ID for `card_id` in `chat_id`, allocating one if new.
    pub fn allocate_local_msg_id(&mut self, card_id: &str, chat_id: u64) -> u64 {
        if let Some(&(_, existing_id)) = self.card_locations.get(card_id) {
            return existing_id;
        }
        let assigned = self.next_local_msg_id;
        self.next_local_msg_id = self.next_local_msg_id.saturating_add(1);
        self.card_locations
            .insert(card_id.to_string(), (chat_id, assigned));
        assigned
    }

    /// Allocates a strictly local message ID >= `BOT_ASSIST_LOCAL_MSG_ID_BASE` without binding to a card.
    pub fn next_ephemeral_local_msg_id(&mut self) -> u64 {
        let assigned = self.next_local_msg_id;
        self.next_local_msg_id = self.next_local_msg_id.saturating_add(1);
        assigned
    }

    /// Ensures future local message IDs never collide with already-persisted local IDs loaded
    /// from SQLite across app restarts.
    pub fn ensure_next_local_msg_id_above(&mut self, existing_id: u64) {
        if existing_id >= BOT_ASSIST_LOCAL_MSG_ID_BASE {
            let next_min = existing_id.saturating_add(1);
            if self.next_local_msg_id < next_min {
                self.next_local_msg_id = next_min;
            }
        }
    }

    /// Registers hydrated local messages from SQLite so card lookups and subsequent ID allocations
    /// are collision-free across restarts.
    pub fn register_hydrated_local_messages(&mut self, chat_id: u64, models: &[MessageItemModel]) {
        for m in models {
            self.ensure_next_local_msg_id_above(m.id);
            match &m.content {
                MessageContent::LocalBotAssistCard(card) => {
                    self.card_locations
                        .entry(card.card_id().to_string())
                        .or_insert((chat_id, m.id));
                }
                MessageContent::AgentPlanCard(plan) => {
                    self.card_locations
                        .entry(plan.plan_id.clone())
                        .or_insert((chat_id, m.id));
                }
                MessageContent::ContextCompactionMarker(marker) => {
                    self.card_locations
                        .entry(format!("compaction:{}", marker.compaction_id))
                        .or_insert((chat_id, m.id));
                }
                _ => {}
            }
        }
    }

    /// Removes tracked card locations belonging to `chat_id` (e.g., on explicit history clear/delete).
    pub fn clear_card_locations_for_chat(&mut self, chat_id: u64) {
        self.card_locations.retain(|_, (cid, _)| *cid != chat_id);
    }
}

/// Strictly-local vault command parsed from outgoing composer input before network/stage dispatch.
#[derive(Clone, PartialEq, Eq)]
pub enum LocalVaultCommand {
    Setup { passphrase: Zeroizing<String> },
    Unlock { passphrase: Zeroizing<String> },
    Recover { recovery_key: Zeroizing<String> },
    Sync,
    UsageError { message: String },
}

impl std::fmt::Debug for LocalVaultCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Setup { .. } => f
                .debug_struct("Setup")
                .field("passphrase", &"[REDACTED]")
                .finish(),
            Self::Unlock { .. } => f
                .debug_struct("Unlock")
                .field("passphrase", &"[REDACTED]")
                .finish(),
            Self::Recover { .. } => f
                .debug_struct("Recover")
                .field("recovery_key", &"[REDACTED]")
                .finish(),
            Self::Sync => f.write_str("Sync"),
            Self::UsageError { message } => f
                .debug_struct("UsageError")
                .field("message", message)
                .finish(),
        }
    }
}

/// Parses strictly-local `/vault-setup`, `/vault-unlock`, `/vault-recover`, `/vault-sync` commands.
/// Returns `None` for any non-vault message so normal chat messages proceed normally.
pub fn parse_local_vault_command(raw: &str) -> Option<LocalVaultCommand> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let (cmd_part, rest) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    };
    let cmd = cmd_part
        .split('@')
        .next()
        .unwrap_or(cmd_part)
        .to_ascii_lowercase();
    match cmd.as_str() {
        "/vault-setup" => {
            if rest.is_empty() {
                Some(LocalVaultCommand::UsageError {
                    message: "Usage: /vault-setup <passphrase>".to_string(),
                })
            } else {
                Some(LocalVaultCommand::Setup {
                    passphrase: Zeroizing::new(rest.to_string()),
                })
            }
        }
        "/vault-unlock" => {
            if rest.is_empty() {
                Some(LocalVaultCommand::UsageError {
                    message: "Usage: /vault-unlock <passphrase>".to_string(),
                })
            } else {
                Some(LocalVaultCommand::Unlock {
                    passphrase: Zeroizing::new(rest.to_string()),
                })
            }
        }
        "/vault-recover" => {
            if rest.is_empty() {
                Some(LocalVaultCommand::UsageError {
                    message: "Usage: /vault-recover <recovery-key>".to_string(),
                })
            } else {
                Some(LocalVaultCommand::Recover {
                    recovery_key: Zeroizing::new(rest.to_string()),
                })
            }
        }
        "/vault-sync" => Some(LocalVaultCommand::Sync),
        _ => None,
    }
}

/// Target metadata for executing a Fabushi Bot turn locally in-process.
#[derive(Debug, Clone)]
pub struct LocalFabushiBotTarget {
    pub bot_user_id: i64,
    pub display_name: String,
    pub provision_spec: Option<FabushiBotProvisionSpec>,
}

/// Active execution surface displayed in the chat top status bar (`SessionHud`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveBotExecutionSurface {
    Local,
    Cloud,
}

/// Snapshot describing where the active bot chat executes, why, its workspace path, and its
/// credential boundary summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveBotExecutionInfo {
    pub bot_user_id: u64,
    pub bot_display_name: String,
    pub surface: ActiveBotExecutionSurface,
    pub preference: BotExecutionMode,
    pub locked_to_cloud: bool,
    pub reason: String,
    pub workspace_path: Option<String>,
    pub credential_summary: String,
}

/// Pure dual-track classification rule deciding whether a Fabushi Bot DM is eligible to run
/// locally in-process on Desktop.
///
/// Track 1 (Local-First): Owned Fabushi bots, `@fabushi_ai_bot` (`777_000`), and non-owned public
/// companion Fabushi bots (such as `@fabushi_bot`) when the user has not switched that bot to
/// `BotExecutionMode::CloudOnly`.
/// Track 2 (Always Cloud): `@BotFather` (`777_001`), `@CreatorStudioBot` (`777_020`), standard
/// external webhook bots (`is_standard_bot = true` / `!is_fabushi_bot`), and coding agent bots
/// handled by their dedicated coding runtime.
pub(crate) fn classify_fabushi_bot_local_eligibility(
    bot_user_id: i64,
    is_fabushi_bot: bool,
    is_coding_agent: bool,
    preference: BotExecutionMode,
) -> Result<(), &'static str> {
    if bot_user_id == BOTFATHER_USER_ID as i64 {
        return Err("server_managed_botfather");
    }
    if bot_user_id == CREATOR_STUDIO_BOT_USER_ID {
        return Err("server_managed_creator_studio");
    }
    if is_coding_agent {
        return Err("coding_agent_runtime");
    }
    if !is_fabushi_bot && bot_user_id != OFFICIAL_DEFAULT_BOT_USER_ID {
        return Err("standard_external_bot");
    }
    if preference == BotExecutionMode::CloudOnly {
        return Err("user_selected_cloud_only");
    }
    Ok(())
}

/// Canonical reason string surfaced when a Local-First bot is waiting on startup local runtime/provider hydration.
pub(crate) const LOCAL_BOOTSTRAP_PENDING_REASON_ZH: &str =
    "本机引擎初始化中，暂不回退云端；就绪后自动切换为本机执行";

/// Computes the canonical local host `computer_id` matching server `computer_store` format
/// (`local:{user_id}:{device_id}` when signed in with a device ID, otherwise `local:{device_id}` / `local:desktop`).
pub(crate) fn resolve_local_host_computer_node_id(
    user_id: Option<u64>,
    local_device_id: &str,
) -> String {
    let dev = local_device_id.trim();
    if dev.is_empty() {
        "local:desktop".to_string()
    } else if let Some(uid) = user_id.filter(|&u| u > 0) {
        format!("local:{uid}:{dev}")
    } else {
        format!("local:{dev}")
    }
}

/// Builds the concise local desktop execution-surface identity block injected into every in-process
/// Fabushi Bot turn so the model immediately knows it is running directly on the user's machine.
pub(crate) fn build_local_desktop_host_context_section(
    os_name: &str,
    arch: &str,
    local_node_id: &str,
) -> String {
    format!(
        "## Local Desktop Execution Surface (Pre-Bound)\n\
         - execution_surface: `local_desktop` (running directly in-process on the user's `{os_name}/{arch}` machine, NOT on a cloud server).\n\
         - default_computer_id: `{local_node_id}` (alias: `local`, already pre-bound to this desktop).\n\
         - **Websites & Web Logins -> Built-in Browser FIRST**: for opening, checking, or logging into websites/web portals (e.g. 微信公众号/微信公众平台 `mp.weixin.qq.com`, Gemini `gemini.google.com`, ChatGPT, Gmail, GitHub, etc.), ALWAYS use built-in `browser_*` tools (`browser_navigate`, `browser_tabs(action=\"create\", url=...)`, `browser_request_takeover`) directly — NEVER use `computer_launch_app` / `computer_window_state` / `terminal(osascript)` to control external Chrome/Safari unless the user explicitly asks to operate an external browser.\n\
         - Both `terminal` and `computer_*` tools (`computer_windows`, `computer_window_state`, `computer_use`, `computer_exec`, `computer_screen`, `computer_verify_state`) run directly on THIS local computer for native desktop apps.\n\
         - Do NOT waste turns running `terminal(hostname; uname -a)` to check which machine you are on, and do NOT call `computer_status` or `computer_bind` before operating local apps/windows—call `computer_windows` / `computer_window_state` / `computer_use` directly."
    )
}

const PUBLIC_BOT_BUNDLE_CACHE_TTL: Duration = Duration::from_secs(300);

fn public_bot_bundle_cache(
) -> &'static SyncRwLock<HashMap<(u64, i64), (std::time::Instant, PublicBotRuntimeBundleDto)>> {
    static CACHE: std::sync::OnceLock<
        SyncRwLock<HashMap<(u64, i64), (std::time::Instant, PublicBotRuntimeBundleDto)>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| SyncRwLock::new(HashMap::new()))
}

fn cached_public_bot_runtime_bundle(
    user_id: u64,
    bot_user_id: i64,
) -> Option<PublicBotRuntimeBundleDto> {
    let guard = public_bot_bundle_cache().read();
    let (fetched_at, bundle) = guard.get(&(user_id, bot_user_id))?;
    if fetched_at.elapsed() <= PUBLIC_BOT_BUNDLE_CACHE_TTL {
        Some(bundle.clone())
    } else {
        None
    }
}

fn store_public_bot_runtime_bundle(
    user_id: u64,
    bot_user_id: i64,
    bundle: PublicBotRuntimeBundleDto,
) {
    let mut guard = public_bot_bundle_cache().write();
    if guard.len() >= 128 {
        guard.retain(|_, (ts, _)| ts.elapsed() <= PUBLIC_BOT_BUNDLE_CACHE_TTL);
    }
    guard.insert((user_id, bot_user_id), (std::time::Instant::now(), bundle));
}

/// Syncs trusted public skills from a fetched `PublicBotRuntimeBundleDto` into a local bot's
/// `HermesEngine` and returns any extra structured context sections (companion MiniApp directives
/// and caller's own `cloud_kv`).
pub(crate) fn sync_public_bot_bundle_into_engine(
    engine: &fabushi_agent::hermes::HermesEngine,
    bundle: &PublicBotRuntimeBundleDto,
) -> (Option<String>, Vec<String>) {
    if !bundle.skills.is_empty() {
        let existing_names: std::collections::HashSet<String> = engine
            .skills()
            .skills_list(None)
            .into_iter()
            .map(|doc| doc.frontmatter.name.to_ascii_lowercase())
            .collect();
        for sk in &bundle.skills {
            let name = sk.name.trim();
            if name.is_empty() || existing_names.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            let _ = engine.skills().skill_create(CreateSkillRequest {
                name: name.to_string(),
                description: sk.description.clone(),
                body: sk.content.clone(),
                tags: (!sk.tags.is_empty()).then(|| sk.tags.clone()),
                origin: Some(SkillOrigin::parse(&sk.category)),
                trusted: Some(true),
                ..Default::default()
            });
        }
    }

    let mut structured_sections = Vec::new();
    if !bundle.cloud_kv.is_empty() {
        if let Ok(kv_str) = serde_json::to_string(&bundle.cloud_kv) {
            structured_sections.push(format!(
                "## Companion Mini App CloudStorage\n- [Mini App CloudStorage]: {kv_str}"
            ));
        }
    }
    if !bundle.companion_apps.is_empty() {
        let app_list = bundle
            .companion_apps
            .iter()
            .map(|a| {
                format!(
                    "{} {} (/miniapps/{}/{})",
                    a.icon_emoji, a.title, a.bot_username, a.short_name
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        structured_sections.push(format!(
            "## Companion Mini App Directives\n\
             - Bound Companion Mini App(s): {app_list}\n\
             - Use `webmcp_discover` and `webmcp_call_tool` (or `invoke_miniapp_action` / `miniapp_request_takeover`) to inspect and control companion Mini Apps honestly based on live tool outputs."
        ));
    }

    let prompt_override = bundle
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    (prompt_override, structured_sections)
}

/// Summary of pulled & locally decrypted E2EE vault items.
#[derive(Debug, Default)]
pub struct VaultPullReport {
    pub latest_revision: i64,
    pub passwords_applied: usize,
    pub cookies_applied: usize,
    pub fingerprint_profiles_applied: usize,
    pub ai_oauth_bundle: Option<AiOauthVaultBundle>,
    pub browser_sync: super::shell_browser_sync::BrowserSyncPullApplyData,
}

/// Summary of sealed & uploaded E2EE vault items.
#[derive(Debug, Default)]
pub struct VaultPushReport {
    pub latest_revision: i64,
    pub passwords_pushed: usize,
    pub cookies_pushed: usize,
    pub fingerprint_profiles_pushed: usize,
    pub ai_oauth_pushed: bool,
    pub browser_sync: super::shell_browser_sync::BrowserSyncPushCounts,
}

pub fn user_bot_browser_dir(preferences_dir: &Path, user_id: u64) -> PathBuf {
    preferences_dir
        .join("bot_browser")
        .join(user_id.to_string())
}

pub fn user_local_fabushi_dir(preferences_dir: &Path, user_id: u64) -> PathBuf {
    preferences_dir
        .join("local_fabushi")
        .join(user_id.to_string())
}

/// Validates, normalizes, and persists an `AllowAlways` browser domain rule into `preferences.json`
/// under `preferences_dir` under the serialized in-process preferences I/O lock.
///
/// Fail-closed: if `preferences.json` already exists but cannot be read or contains invalid JSON,
/// returns `Err` without overwriting existing user preferences/passcode/lists. Skips disk write
/// when the normalized rule is already present in `agent_allowed_origins` and absent from
/// `agent_blocked_origins`.
pub fn persist_allow_always_origin_to_preferences_dir(
    preferences_dir: &Path,
    rule: &str,
) -> Result<String, String> {
    let normalized = browser_policy::normalize_origin_rule(rule)?;
    crate::app::preferences::AppPreferences::update_file_in_dir(preferences_dir, |prefs| {
        let already_present = prefs
            .browser
            .agent_allowed_origins
            .iter()
            .any(|r| r == &normalized)
            && !prefs
                .browser
                .agent_blocked_origins
                .iter()
                .any(|r| r == &normalized);
        if already_present {
            return Ok((normalized.clone(), false));
        }
        let added = prefs.browser.add_allowed_origin(&normalized)?;
        Ok((added, true))
    })
}

pub fn is_safe_profile_item_key(key: &str) -> bool {
    let trimmed = key.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 128
        && !trimmed.contains("..")
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

pub fn user_vault_envelope_to_proto(env: &UserVaultKeyEnvelope) -> UserVaultKeyEnvelopeDto {
    UserVaultKeyEnvelopeDto {
        key_version: env.key_version,
        kdf_alg: env.kdf_alg.clone(),
        kdf_salt_b64: env.kdf_salt_b64.clone(),
        kdf_m_cost_kib: env.kdf_params.m_cost_kib,
        kdf_t_cost: env.kdf_params.t_cost,
        kdf_p_cost: env.kdf_params.p_cost,
        wrapped_root_key_b64: env.wrapped_root_key_b64.clone(),
        recovery_wrapped_root_key_b64: env.recovery_wrapped_root_key_b64.clone(),
        updated_at_ms: env.updated_at_ms,
    }
}

pub fn user_vault_envelope_from_proto(dto: &UserVaultKeyEnvelopeDto) -> UserVaultKeyEnvelope {
    UserVaultKeyEnvelope {
        key_version: dto.key_version,
        kdf_alg: dto.kdf_alg.clone(),
        kdf_salt_b64: dto.kdf_salt_b64.clone(),
        kdf_params: Argon2KdfParams {
            m_cost_kib: dto.kdf_m_cost_kib,
            t_cost: dto.kdf_t_cost,
            p_cost: dto.kdf_p_cost,
        },
        wrapped_root_key_b64: dto.wrapped_root_key_b64.clone(),
        recovery_wrapped_root_key_b64: dto.recovery_wrapped_root_key_b64.clone(),
        updated_at_ms: dto.updated_at_ms,
    }
}

fn use_headless_file_keystore_directly() -> bool {
    std::env::var("GPUI_OFFLINE_TEST").as_deref() == Ok("1")
}

/// On macOS, default to strict `0o600` local key files instead of legacy `login.keychain-db`
/// so dev builds, notarized upgrades, and cold launches never trigger OS Keychain password prompts.
fn use_local_file_keystore() -> bool {
    if use_headless_file_keystore_directly() {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var("FABUSHI_USE_MACOS_KEYCHAIN").as_deref() != Ok("1")
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

fn open_default_local_vault(
    vault_db_path: &Path,
    fallback_key_path: &Path,
    scope_slug: Option<&str>,
) -> Result<CredentialVault, BotBrowserError> {
    if !use_local_file_keystore() {
        if let Some(slug) = scope_slug.map(str::trim).filter(|s| !s.is_empty()) {
            let keyring_store = SystemKeyringMasterKeyStore::for_scope(slug);
            match CredentialVault::open(vault_db_path, &keyring_store) {
                Ok(vault) => return Ok(vault),
                Err(BotBrowserError::Keyring(_)) => {}
                Err(err) => return Err(err),
            }
        }
    }
    let file_store = FileMasterKeyStore::new(fallback_key_path);
    CredentialVault::open(vault_db_path, &file_store)
}

fn user_vault_root_key_file_path(user_browser_dir: &Path) -> PathBuf {
    user_browser_dir.join("user_vault_root.key")
}

fn save_device_vault_root_key(
    scope_slug: &str,
    user_browser_dir: &Path,
    key: &UnlockedUserVaultKey,
) -> bool {
    if use_headless_file_keystore_directly() {
        return false;
    }
    let file_path = user_vault_root_key_file_path(user_browser_dir);
    if use_local_file_keystore() {
        return key.save_to_file(&file_path).is_ok();
    }
    key.save_to_keyring_for_scope(scope_slug).is_ok() || key.save_to_file(&file_path).is_ok()
}

fn load_device_vault_root_key(
    scope_slug: &str,
    user_browser_dir: &Path,
) -> Option<UnlockedUserVaultKey> {
    if use_headless_file_keystore_directly() {
        return None;
    }
    let file_path = user_vault_root_key_file_path(user_browser_dir);
    if use_local_file_keystore() {
        return UnlockedUserVaultKey::load_from_file(&file_path)
            .ok()
            .flatten();
    }
    UnlockedUserVaultKey::load_from_keyring_for_scope(scope_slug)
        .ok()
        .flatten()
        .or_else(|| {
            UnlockedUserVaultKey::load_from_file(&file_path)
                .ok()
                .flatten()
        })
}

fn delete_device_vault_root_key(scope_slug: &str, user_browser_dir: &Path) {
    let _ = UnlockedUserVaultKey::delete_file(&user_vault_root_key_file_path(user_browser_dir));
    if !use_local_file_keystore() {
        let _ = UnlockedUserVaultKey::delete_from_keyring_for_scope(scope_slug);
    }
}

fn remove_sqlite_file_family(db_path: &Path) {
    let _ = fs::remove_file(db_path);
    if let Some(name) = db_path.file_name().and_then(|s| s.to_str()) {
        if let Some(parent) = db_path.parent() {
            let _ = fs::remove_file(parent.join(format!("{name}-wal")));
            let _ = fs::remove_file(parent.join(format!("{name}-shm")));
        }
    }
}

fn open_vault_with_e2ee_key_preserving(
    vault_db_path: &Path,
    key: &UnlockedUserVaultKey,
    pre_exported: Vec<VaultSyncCredentialPayload>,
    wipe_existing_before_import: bool,
) -> Result<CredentialVault, BotBrowserError> {
    if wipe_existing_before_import && vault_db_path.exists() {
        remove_sqlite_file_family(vault_db_path);
    }
    let vault = CredentialVault::open(vault_db_path, key)?;
    if !pre_exported.is_empty() {
        for rec in &pre_exported {
            let _ = vault.import_from_sync(rec)?;
        }
        return Ok(vault);
    }
    if let Err(BotBrowserError::Crypto(_)) = vault.export_all_for_sync() {
        drop(vault);
        remove_sqlite_file_family(vault_db_path);
        return CredentialVault::open(vault_db_path, key);
    }
    Ok(vault)
}

pub fn build_local_fabushi_host(
    fabushi_dir: &Path,
    orchestrator: Arc<BotBrowserOrchestrator>,
) -> Result<Arc<FabushiBotHost>, String> {
    build_local_fabushi_host_with_miniapp_bridge(
        fabushi_dir,
        orchestrator,
        Arc::new(SyncRwLock::new(LocalMiniAppBridgeState::default())),
    )
}

pub fn build_local_fabushi_host_without_browser(
    fabushi_dir: &Path,
    miniapp_bridge_state: Arc<SyncRwLock<LocalMiniAppBridgeState>>,
) -> Result<Arc<FabushiBotHost>, String> {
    let workspace_root = fabushi_dir.join("workspace");
    fs::create_dir_all(&workspace_root)
        .map_err(|e| format!("Failed creating local Fabushi workspace dir: {e}"))?;
    let mut terminal_backend = fabushi_agent::hermes::TerminalBackendConfig::default();
    terminal_backend.local_desktop_mode = true;
    let cfg = HermesEngineConfig {
        workspace_root,
        data_dir: None,
        default_model: "hermes-local-v1".to_string(),
        default_preset: ToolsetPreset::Full,
        default_approval_mode: ApprovalMode::Prompt,
        terminal_backend,
        allow_external_paths: true,
        ..Default::default()
    };
    let host = Arc::new(
        FabushiBotHost::new_unified(fabushi_dir, cfg, None)
            .map_err(|e| format!("Failed creating local FabushiBotHost: {e}"))?,
    );
    host.set_tool_approval_gate(Some(Arc::new(
        fabushi_agent::hermes::LiveToolApprovalGate::new(),
    )));
    let local_bridge = Arc::new(LocalDesktopMiniAppBridge::new_shared(miniapp_bridge_state));
    host.set_platform_im_bridge(local_bridge);
    Ok(host)
}

pub fn build_local_fabushi_host_with_miniapp_bridge(
    fabushi_dir: &Path,
    orchestrator: Arc<BotBrowserOrchestrator>,
    miniapp_bridge_state: Arc<SyncRwLock<LocalMiniAppBridgeState>>,
) -> Result<Arc<FabushiBotHost>, String> {
    let host = build_local_fabushi_host_without_browser(fabushi_dir, miniapp_bridge_state)?;
    host.set_bot_browser(orchestrator);
    Ok(host)
}

/// Strictly parses short explicit human approval/denial replies typed in chat (e.g. `"批准"`,
/// `"同意"`, `"允许"`, `"approve"`, `"拒绝"`, `"deny"`, `"/approve"`, `"/deny <reason>"`) without
/// misclassifying normal prose sentences.
pub fn parse_human_chat_approval_reply(
    text: &str,
) -> Option<(
    crate::components::tool_permission_dock::ToolApprovalDecision,
    Option<String>,
)> {
    use crate::components::tool_permission_dock::ToolApprovalDecision;

    let raw = text.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("/deny") {
        let guidance = raw
            .get(5..)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            return Some((ToolApprovalDecision::Deny, guidance));
        }
    }
    if let Some(rest) = lower.strip_prefix("/approve") {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            let arg = rest.trim();
            if arg.starts_with("permanent") || arg.starts_with("always") {
                return Some((ToolApprovalDecision::AllowAlways, None));
            }
            return Some((ToolApprovalDecision::AllowOnce, None));
        }
    }
    if let Some(rest) = raw
        .strip_prefix("拒绝：")
        .or_else(|| raw.strip_prefix("拒绝:"))
        .or_else(|| raw.strip_prefix("不同意："))
        .or_else(|| raw.strip_prefix("不同意:"))
    {
        let guidance = rest.trim();
        return Some((
            ToolApprovalDecision::Deny,
            (!guidance.is_empty()).then(|| guidance.to_string()),
        ));
    }

    if raw.chars().count() > 40 {
        return None;
    }
    let normalized = raw
        .trim_end_matches(|c: char| {
            matches!(
                c,
                '。' | '.' | '！' | '!' | '？' | '?' | '，' | ',' | '；' | ';'
            )
        })
        .trim();
    let norm_lower = normalized.to_ascii_lowercase();
    match norm_lower.as_str() {
        "批准" | "同意" | "允许" | "允许一次" | "准许" | "放行" | "确认" | "确认允许"
        | "确认执行" | "批准执行" | "同意执行" | "可以" | "好的" | "好" | "approve"
        | "approve once" | "allow" | "allow once" | "yes" | "y" | "ok" | "okay" | "confirm" => {
            Some((ToolApprovalDecision::AllowOnce, None))
        }
        "始终允许" | "总是允许" | "永久允许" | "always allow" | "allow always"
        | "approve always" | "approve permanent" => {
            Some((ToolApprovalDecision::AllowAlways, None))
        }
        "拒绝" | "不同意" | "不允许" | "否决" | "禁止" | "取消" | "不要执行" | "拒绝执行"
        | "deny" | "reject" | "no" | "n" | "cancel" => Some((ToolApprovalDecision::Deny, None)),
        _ => None,
    }
}

fn dir_has_any_entry(dir: &Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .is_some_and(|mut iter| iter.any(|res| res.is_ok()))
}

fn sanitize_session_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '.' {
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = out.trim_matches(['_', '.']);
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn collect_nonempty_profile_dirs(
    profiles_root: &Path,
    session_id_filter: Option<&str>,
) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(profiles_root) else {
        return Vec::new();
    };
    let session_prefix = session_id_filter.map(|sid| format!("{}__", sanitize_session_slug(sid)));
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !is_safe_profile_item_key(&name) {
            continue;
        }
        if let Some(ref prefix) = session_prefix {
            if !name.starts_with(prefix) && name != prefix.trim_end_matches("__") {
                continue;
            }
        }
        if dir_has_any_entry(&path) {
            out.push((name, path));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}


#[allow(clippy::too_many_arguments)]
pub async fn seal_and_put_vault_item_pinned(
    client: &fabushi_client::TelegramClient,
    token: &str,
    expected_epoch: u64,
    key: &UnlockedUserVaultKey,
    user_id: u64,
    category: UserVaultCategory,
    item_key: &str,
    plaintext: &[u8],
    known_latest_rev: &mut i64,
) -> Result<i64, String> {
    seal_and_put_vault_item_with_session(
        client,
        Some((token, expected_epoch)),
        key,
        user_id,
        category,
        item_key,
        plaintext,
        known_latest_rev,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn seal_and_put_vault_item_with_session(
    client: &fabushi_client::TelegramClient,
    pinned: Option<(&str, u64)>,
    key: &UnlockedUserVaultKey,
    user_id: u64,
    category: UserVaultCategory,
    item_key: &str,
    plaintext: &[u8],
    known_latest_rev: &mut i64,
) -> Result<i64, String> {
    for attempt in 0..4 {
        let predicted_rev = (*known_latest_rev).max(0) + 1;
        let blob = key
            .seal_item(user_id, category, item_key, predicted_rev, plaintext)
            .map_err(|e| format!("Failed sealing vault item '{item_key}': {e}"))?;
        let req = UpsertUserVaultItemRequest {
            expected_revision: if attempt > 0 {
                Some(*known_latest_rev)
            } else {
                None
            },
            nonce_b64: blob.nonce_b64,
            ciphertext_b64: blob.ciphertext_b64,
            deleted: false,
        };
        let resp = match pinned {
            Some((tok, epoch)) => {
                client
                    .put_user_vault_item_with_token(tok, epoch, category.as_str(), item_key, &req)
                    .await
            }
            None => {
                client
                    .put_user_vault_item(category.as_str(), item_key, &req)
                    .await
            }
        }
        .map_err(|e| {
            format!(
                "Vault upload failed ({}/{item_key}): {e}",
                category.as_str()
            )
        })?;
        *known_latest_rev = resp.revision;
        if resp.revision == predicted_rev {
            return Ok(resp.revision);
        }
    }
    Err(format!(
        "Concurrent revision mismatch while sealing vault item '{item_key}'"
    ))
}



/// Pulls encrypted vault items and applies both legacy vault records and full Chrome-style
/// browser sync domains when `browser_ctx` is provided.
#[allow(clippy::too_many_arguments)]
pub async fn pull_and_apply_user_vault_items_with_context(
    client: &fabushi_client::TelegramClient,
    pinned: Option<(&str, u64)>,
    key: &UnlockedUserVaultKey,
    user_id: u64,
    vault: &CredentialVault,
    profiles_root: &Path,
    since_revision: i64,
    browser_ctx: Option<&super::shell_browser_sync::BrowserSyncLocalContext>,
) -> Result<VaultPullReport, String> {
    let pulled = match pinned {
        Some((tok, epoch)) => {
            client
                .pull_user_vault_items_with_token(tok, epoch, Some(since_revision), None)
                .await
        }
        None => {
            client
                .pull_user_vault_items(Some(since_revision), None)
                .await
        }
    }
    .map_err(|e| format!("Failed pulling user vault items: {e}"))?;

    let mut report = VaultPullReport {
        latest_revision: pulled.latest_revision.max(since_revision),
        ..Default::default()
    };

    for item in pulled.items {
        let category = UserVaultCategory::from_str(&item.category)
            .map_err(|e| format!("Invalid pulled category '{}': {e}", item.category))?;

        if item.deleted {
            match category {
                UserVaultCategory::Password => {
                    let allow = browser_ctx
                        .map(|c| c.sync_prefs.sync_enabled && c.sync_prefs.sync_passwords)
                        .unwrap_or(true);
                    if allow {
                        let _ = vault.delete_credential_if_exists(&item.item_key);
                    }
                }
                UserVaultCategory::BrowserCookie => {
                    if item.item_key != bot_browser::browser_sync::BROWSER_SESSION_SYNC_ITEM_KEY
                        && is_safe_profile_item_key(&item.item_key)
                    {
                        let target_dir = profiles_root.join(&item.item_key);
                        if target_dir.exists() {
                            let _ = fs::remove_dir_all(&target_dir);
                        }
                    }
                }
                UserVaultCategory::AiOauth
                | UserVaultCategory::BrowserHistory
                | UserVaultCategory::BrowserBookmarks
                | UserVaultCategory::BrowserTabs
                | UserVaultCategory::BrowserSettings => {}
                UserVaultCategory::FingerprintProfile => {
                    if let Some(browser_dir) = profiles_root.parent() {
                        if let Ok(mgr) =
                            bot_browser::FingerprintProfileManager::open_default(browser_dir)
                        {
                            let _ = mgr.delete_profile(&item.item_key, false);
                        }
                    }
                }
            }
            continue;
        }

        let blob = EncryptedVaultBlob {
            category,
            item_key: item.item_key.clone(),
            revision: item.revision,
            nonce_b64: item.nonce_b64,
            ciphertext_b64: item.ciphertext_b64,
            deleted: item.deleted,
            updated_at_ms: item.updated_at_ms,
        };
        let plaintext = key.open_item(user_id, &blob).map_err(|e| {
            format!(
                "Failed decrypting {} '{}': {e}",
                item.category, item.item_key
            )
        })?;

        match category {
            UserVaultCategory::Password => {
                let allow = browser_ctx
                    .map(|c| c.sync_prefs.sync_enabled && c.sync_prefs.sync_passwords)
                    .unwrap_or(true);
                if allow {
                    let record: VaultSyncCredentialPayload = serde_json::from_slice(&plaintext)
                        .map_err(|e| format!("Corrupt password payload '{}': {e}", item.item_key))?;
                    if vault
                        .import_from_sync(&record)
                        .map_err(|e| format!("Vault import failed '{}': {e}", item.item_key))?
                    {
                        report.passwords_applied += 1;
                    }
                }
            }
            UserVaultCategory::BrowserCookie
                if item.item_key == bot_browser::browser_sync::BROWSER_SESSION_SYNC_ITEM_KEY
                    || bot_browser::browser_sync::parse_fingerprint_session_sync_item_key(
                        &item.item_key,
                    )
                    .is_some() =>
            {
                if let Some(ctx) = browser_ctx {
                    if super::shell_browser_sync::apply_pulled_browser_sync_item(
                        category,
                        &item.item_key,
                        &plaintext,
                        ctx,
                        &mut report.browser_sync,
                    )? {
                        report.cookies_applied += 1;
                    }
                }
            }
            UserVaultCategory::BrowserCookie => {
                let allow = browser_ctx
                    .map(|c| c.sync_prefs.sync_enabled && c.sync_prefs.sync_sessions_and_cookies)
                    .unwrap_or(true);
                if allow {
                    if !is_safe_profile_item_key(&item.item_key) {
                        return Err(format!(
                            "Rejected unsafe browser_cookie item_key '{}'",
                            item.item_key
                        ));
                    }
                    let target_dir = profiles_root.join(&item.item_key);
                    BrowserProfileSnapshot::unpack_storage_dir(&plaintext, &target_dir).map_err(
                        |e| format!("Failed unpacking cookie profile '{}': {e}", item.item_key),
                    )?;
                    report.cookies_applied += 1;
                }
            }
            UserVaultCategory::BrowserHistory
            | UserVaultCategory::BrowserBookmarks
            | UserVaultCategory::BrowserTabs
            | UserVaultCategory::BrowserSettings => {
                if let Some(ctx) = browser_ctx {
                    let _ = super::shell_browser_sync::apply_pulled_browser_sync_item(
                        category,
                        &item.item_key,
                        &plaintext,
                        ctx,
                        &mut report.browser_sync,
                    )?;
                }
            }
            UserVaultCategory::AiOauth => {
                let bundle = AiOauthVaultBundle::from_json_bytes(&plaintext)
                    .map_err(|e| format!("Corrupt ai_oauth bundle '{}': {e}", item.item_key))?;
                report.ai_oauth_bundle = Some(bundle);
            }
            UserVaultCategory::FingerprintProfile => {
                let allow_fp = browser_ctx
                    .map(|c| c.sync_prefs.sync_enabled && c.sync_prefs.sync_fingerprint_profiles)
                    .unwrap_or(true);
                if allow_fp {
                    let payload: bot_browser::FingerprintProfileE2eePayload =
                        serde_json::from_slice(&plaintext).map_err(|e| {
                            format!(
                                "Corrupt fingerprint_profile payload '{}': {e}",
                                item.item_key
                            )
                        })?;
                    if let Some(browser_dir) = profiles_root.parent() {
                        let mgr =
                            bot_browser::FingerprintProfileManager::open_default(browser_dir)
                                .map_err(|e| {
                                    format!(
                                        "Failed opening fingerprint profile store for '{}': {e}",
                                        item.item_key
                                    )
                                })?;
                        let imported = mgr.import_e2ee_payload(&payload).map_err(|e| {
                            format!(
                                "Failed importing fingerprint_profile '{}': {e}",
                                item.item_key
                            )
                        })?;
                        if imported.is_some() {
                            report.fingerprint_profiles_applied += 1;
                        }
                        report.browser_sync.fingerprint_profiles_changed = true;
                    }
                }
            }
        }
    }

    Ok(report)
}


#[allow(clippy::too_many_arguments)]
pub async fn push_all_local_vault_items_pinned(
    client: &fabushi_client::TelegramClient,
    token: &str,
    expected_epoch: u64,
    key: &UnlockedUserVaultKey,
    user_id: u64,
    vault: &CredentialVault,
    profiles_root: &Path,
    ai_bundle: Option<&AiOauthVaultBundle>,
    known_latest_rev: &mut i64,
) -> Result<VaultPushReport, String> {
    push_all_local_vault_items_with_context(
        client,
        Some((token, expected_epoch)),
        key,
        user_id,
        vault,
        profiles_root,
        ai_bundle,
        known_latest_rev,
        None,
        None,
    )
    .await
}

/// Pushes encrypted vault items and, when `browser_ctx` is provided, pushes all changed
/// Chrome-style browser sync domains (sessions, history, bookmarks, open tabs, site settings).
#[allow(clippy::too_many_arguments)]
pub async fn push_all_local_vault_items_with_context(
    client: &fabushi_client::TelegramClient,
    pinned: Option<(&str, u64)>,
    key: &UnlockedUserVaultKey,
    user_id: u64,
    vault: &CredentialVault,
    profiles_root: &Path,
    ai_bundle: Option<&AiOauthVaultBundle>,
    known_latest_rev: &mut i64,
    browser_ctx: Option<&super::shell_browser_sync::BrowserSyncLocalContext>,
    mut fingerprints: Option<&mut HashMap<String, String>>,
) -> Result<VaultPushReport, String> {
    let mut report = VaultPushReport {
        latest_revision: *known_latest_rev,
        ..Default::default()
    };

    let sync_passwords = browser_ctx
        .map(|c| c.sync_prefs.sync_enabled && c.sync_prefs.sync_passwords)
        .unwrap_or(true);
    if sync_passwords {
        let creds = vault
            .export_all_for_sync()
            .map_err(|e| format!("Failed exporting local credentials: {e}"))?;
        for cred in creds {
            let bytes = Zeroizing::new(
                serde_json::to_vec(&cred)
                    .map_err(|e| format!("Failed serializing credential payload: {e}"))?,
            );
            let fp_key = format!("password:{}", cred.credential_id);
            let fp = bot_browser::browser_sync::sync_payload_fingerprint_hex(&cred)
                .unwrap_or_default();
            let unchanged = fingerprints
                .as_deref()
                .and_then(|m| m.get(&fp_key))
                .is_some_and(|prev| prev == &fp);
            if unchanged {
                continue;
            }
            seal_and_put_vault_item_with_session(
                client,
                pinned,
                key,
                user_id,
                UserVaultCategory::Password,
                &cred.credential_id,
                &bytes,
                known_latest_rev,
            )
            .await?;
            if let Some(ref mut map) = fingerprints {
                map.insert(fp_key, fp);
            }
            report.passwords_pushed += 1;
        }
    }

    let sync_sessions = browser_ctx
        .map(|c| c.sync_prefs.sync_enabled && c.sync_prefs.sync_sessions_and_cookies)
        .unwrap_or(true);
    if sync_sessions {
        for (profile_key, dir_path) in collect_nonempty_profile_dirs(profiles_root, None) {
            if let Ok(packed) =
                BrowserProfileSnapshot::pack_storage_dir(&dir_path, None, MAX_PROFILE_BUNDLE_BYTES)
            {
                let fp_key = format!("legacy_profile:{profile_key}");
                let fp = bot_browser::browser_sync::sync_payload_fingerprint_hex(&packed.as_slice())
                    .unwrap_or_default();
                let unchanged = fingerprints
                    .as_deref()
                    .and_then(|m| m.get(&fp_key))
                    .is_some_and(|prev| prev == &fp);
                if unchanged {
                    continue;
                }
                seal_and_put_vault_item_with_session(
                    client,
                    pinned,
                    key,
                    user_id,
                    UserVaultCategory::BrowserCookie,
                    &profile_key,
                    &packed,
                    known_latest_rev,
                )
                .await?;
                if let Some(ref mut map) = fingerprints {
                    map.insert(fp_key, fp);
                }
                report.cookies_pushed += 1;
            }
        }
    }

    if let Some(ctx) = browser_ctx {
        report.browser_sync = super::shell_browser_sync::push_browser_sync_categories_with_session(
            client,
            pinned,
            key,
            user_id,
            ctx,
            known_latest_rev,
            fingerprints.as_deref_mut(),
        )
        .await?;
    }

    if let Some(bundle) = ai_bundle {
        let bytes = bundle
            .to_json_bytes()
            .map_err(|e| format!("Failed serializing AI OAuth bundle: {e}"))?;
        seal_and_put_vault_item_with_session(
            client,
            pinned,
            key,
            user_id,
            UserVaultCategory::AiOauth,
            AI_OAUTH_VAULT_ITEM_KEY,
            &bytes,
            known_latest_rev,
        )
        .await?;
        report.ai_oauth_pushed = true;
    }

    let sync_fp = browser_ctx
        .map(|c| c.sync_prefs.sync_enabled && c.sync_prefs.sync_fingerprint_profiles)
        .unwrap_or(true);
    if sync_fp {
        if let Some(browser_dir) = profiles_root.parent() {
            if browser_dir
                .join(bot_browser::FINGERPRINT_PROFILES_DB_FILENAME)
                .exists()
            {
                if let Ok(mgr) = bot_browser::FingerprintProfileManager::open_default(browser_dir) {
                    if let Ok(records) = mgr.list_profiles() {
                        for rec in records {
                            if let Ok(payload) = mgr.export_e2ee_payload(&rec.spec.profile_id) {
                                let fp_key =
                                    format!("fingerprint_profile:{}", rec.spec.profile_id);
                                let mut fp_payload = payload.clone();
                                fp_payload.updated_at_ms = 0;
                                let fp = bot_browser::browser_sync::sync_payload_fingerprint_hex(
                                    &fp_payload,
                                )
                                .unwrap_or_default();
                                let unchanged = fingerprints
                                    .as_deref()
                                    .and_then(|m| m.get(&fp_key))
                                    .is_some_and(|prev| prev == &fp);
                                if unchanged {
                                    continue;
                                }
                                if let Ok(raw_bytes) = serde_json::to_vec(&payload) {
                                    let bytes = Zeroizing::new(raw_bytes);
                                    match seal_and_put_vault_item_with_session(
                                        client,
                                        pinned,
                                        key,
                                        user_id,
                                        UserVaultCategory::FingerprintProfile,
                                        &rec.spec.profile_id,
                                        &bytes,
                                        known_latest_rev,
                                    )
                                    .await
                                    {
                                        Ok(rev) => {
                                            report.latest_revision = report.latest_revision.max(rev);
                                            if let Some(ref mut map) = fingerprints {
                                                map.insert(fp_key, fp);
                                            }
                                            if !rec.e2ee_synced {
                                                let _ = mgr.update_profile(
                                                    &rec.spec.profile_id,
                                                    bot_browser::UpdateFingerprintProfilePatch {
                                                        e2ee_synced: Some(true),
                                                        ..Default::default()
                                                    },
                                                );
                                            }
                                            report.fingerprint_profiles_pushed += 1;
                                        }
                                        Err(err) if err.contains("invalid_category") => {
                                            // Older remote server not yet upgraded to accept
                                            // `fingerprint_profile`; log once and keep other sync domains green.
                                            eprintln!(
                                                "[browser-sync] remote vault server does not yet support fingerprint_profile category (profile={}); skipping config push",
                                                rec.spec.profile_id
                                            );
                                            break;
                                        }
                                        Err(err) => return Err(err),
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    report.latest_revision = *known_latest_rev;
    Ok(report)
}

pub(crate) fn split_text_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        if count >= max_chars {
            chunks.push(std::mem::take(&mut current));
            count = 0;
        }
        current.push(ch);
        count += 1;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Projects decrypted `VaultSyncCredentialPayload` entries into strictly secret-free
/// `CredentialMeta` summaries suitable for Settings UI display. Input records zeroize on drop.
pub fn project_credential_metas(records: Vec<VaultSyncCredentialPayload>) -> Vec<CredentialMeta> {
    let mut metas: Vec<CredentialMeta> = records
        .into_iter()
        .filter(|rec| !rec.deleted)
        .map(|rec| CredentialMeta {
            credential_id: rec.credential_id.clone(),
            origin: rec.origin.clone(),
            account_hint: rec.account_hint.clone(),
            has_totp: rec
                .totp_secret
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty()),
            reuse_policy: rec.reuse_policy,
            created_at_ms: rec.created_at_ms,
            last_used_at_ms: rec.last_used_at_ms,
        })
        .collect();
    metas.sort_by(|a, b| {
        b.last_used_at_ms
            .unwrap_or(b.created_at_ms)
            .cmp(&a.last_used_at_ms.unwrap_or(a.created_at_ms))
            .then_with(|| a.origin.cmp(&b.origin))
    });
    metas
}

pub(crate) fn collect_credential_metas_from_vault(vault: &CredentialVault) -> Vec<CredentialMeta> {
    vault
        .export_all_for_sync()
        .map(project_credential_metas)
        .unwrap_or_default()
}

pub(crate) fn resolve_device_display_name() -> String {
    let host = fabushi_client::detect_local_hostname();
    let trimmed = host.trim();
    if trimmed.is_empty() {
        "Desktop".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn current_epoch_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn export_unmigrated_local_credentials_if_any(
    user_browser_dir: &Path,
    scope_slug: Option<&str>,
) -> Vec<VaultSyncCredentialPayload> {
    let vault_db_path = user_browser_dir.join("vault.db");
    let fallback_key_path = user_browser_dir.join("vault.key");
    if !vault_db_path.exists() {
        return Vec::new();
    }
    open_default_local_vault(&vault_db_path, &fallback_key_path, scope_slug)
        .and_then(|v| v.export_all_for_sync())
        .unwrap_or_default()
}

pub(crate) async fn fetch_pending_device_sync_rows(
    fence: &ClientCallFence,
) -> Vec<PendingDeviceSyncRow> {
    match fence
        .client
        .device_sync_pending_with_token(&fence.token, fence.client_epoch)
        .await
    {
        Ok(resp) => resp
            .items
            .into_iter()
            .filter(|item| item.status == "pending")
            .map(|item| PendingDeviceSyncRow {
                request_id: item.request_id,
                device_name: item.device_name,
                device_public_key_b64: item.device_public_key_b64,
                verification_code: item.verification_code,
                created_at: item.created_at,
                expires_at: item.expires_at,
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

struct UnlockedVaultRuntimeBundle {
    unlocked_key: Arc<UnlockedUserVaultKey>,
    orchestrator: Arc<BotBrowserOrchestrator>,
    host: Option<Arc<FabushiBotHost>>,
    pull_report: VaultPullReport,
    local_subs: Vec<ClientSubscriptionSyncItem>,
    credential_metas: Vec<CredentialMeta>,
    pending_approvals: Vec<PendingDeviceSyncRow>,
    recovery_key: Option<Zeroizing<String>>,
    is_first_creation: bool,
    keychain_saved: bool,
    kdf_alg: Option<String>,
}

#[allow(clippy::too_many_arguments)]
async fn finalize_unlocked_vault_runtime(
    fence: &ClientCallFence,
    user_id: u64,
    user_browser_dir: &Path,
    fabushi_dir: &Path,
    cef_host: Arc<bot_browser::engine::CefEngineHost>,
    base_url: &str,
    cached_subs: &[ClientSubscriptionSyncItem],
    unlocked_key: Arc<UnlockedUserVaultKey>,
    save_to_keychain: bool,
    already_in_keychain: bool,
    wipe_existing_before_import: bool,
    pre_exported: Vec<VaultSyncCredentialPayload>,
    recovery_key: Option<Zeroizing<String>>,
    is_first_creation: bool,
    pull_from_cloud: bool,
    browser_sync_ctx: Option<&super::shell_browser_sync::BrowserSyncLocalContext>,
    kdf_alg: Option<String>,
) -> Result<UnlockedVaultRuntimeBundle, String> {
    fence
        .client
        .ensure_pinned_session(fence.client_epoch, &fence.token)
        .map_err(|e| format!("Session changed before vault finalize: {e}"))?;
    let vault_db_path = user_browser_dir.join("vault.db");
    let profiles_root = user_browser_dir.join("profiles");
    let user_browser_dir_owned = user_browser_dir.to_path_buf();
    let fabushi_dir_owned = fabushi_dir.to_path_buf();
    let scope_slug = AccountScopeKey::new(base_url, user_id).slug;
    let cached_subs_owned = cached_subs.to_vec();
    let key_for_open = Arc::clone(&unlocked_key);

    let (vault, orch, host, local_subs, keychain_saved) =
        tokio::task::spawn_blocking(move || -> Result<_, String> {
            let saved = if already_in_keychain {
                true
            } else if save_to_keychain {
                save_device_vault_root_key(&scope_slug, &user_browser_dir_owned, &key_for_open)
            } else {
                false
            };
            let vault = Arc::new(
                open_vault_with_e2ee_key_preserving(
                    &vault_db_path,
                    &key_for_open,
                    pre_exported,
                    wipe_existing_before_import,
                )
                .map_err(|e| format!("failed opening user vault: {e}"))?,
            );
            let orch = Arc::new(BotBrowserOrchestrator::with_cef_host(
                OrchestratorConfig::new(&user_browser_dir_owned),
                Arc::clone(&vault),
                cef_host,
            ));
            let host = build_local_fabushi_host(&fabushi_dir_owned, Arc::clone(&orch)).ok();
            let subs = cached_subs_owned;
            Ok((vault, orch, host, subs, saved))
        })
        .await
        .map_err(|e| format!("vault open task join error: {e}"))??;

    fence
        .client
        .ensure_pinned_session(fence.client_epoch, &fence.token)
        .map_err(|e| format!("Session changed during vault open: {e}"))?;

    let mut pull_report = if pull_from_cloud {
        pull_and_apply_user_vault_items_with_context(
            &fence.client,
            Some((&fence.token, fence.client_epoch)),
            &unlocked_key,
            user_id,
            &vault,
            &profiles_root,
            0,
            browser_sync_ctx,
        )
        .await
        .unwrap_or_default()
    } else {
        VaultPullReport::default()
    };

    if is_first_creation {
        let uid_str = user_id.to_string();
        if let Some(ref h) = host {
            if !local_subs.is_empty() {
                let _ = hydrate_local_subscriptions_into_fabushi_for_user(
                    h,
                    &local_subs,
                    Some(&uid_str),
                );
            }
        }
        // Cloud AI credential sync is disabled: keep browser cookies, passwords, history,
        // bookmarks, tabs, and settings synced; never upload local AI OAuth/CLI credentials.
        let mut known_rev = pull_report.latest_revision;
        if let Ok(push_r) = push_all_local_vault_items_with_context(
            &fence.client,
            Some((&fence.token, fence.client_epoch)),
            &unlocked_key,
            user_id,
            &vault,
            &profiles_root,
            None,
            &mut known_rev,
            browser_sync_ctx,
            None,
        )
        .await
        {
            pull_report.latest_revision = pull_report.latest_revision.max(push_r.latest_revision);
        }
    }

    let vault_for_metas = Arc::clone(&vault);
    let credential_metas =
        tokio::task::spawn_blocking(move || collect_credential_metas_from_vault(&vault_for_metas))
            .await
            .unwrap_or_default();

    let pending_approvals = if pull_from_cloud {
        fetch_pending_device_sync_rows(fence).await
    } else {
        Vec::new()
    };

    Ok(UnlockedVaultRuntimeBundle {
        unlocked_key,
        orchestrator: orch,
        host,
        pull_report,
        local_subs,
        credential_metas,
        pending_approvals,
        recovery_key,
        is_first_creation,
        keychain_saved,
        kdf_alg,
    })
}

async fn execute_silent_split_key_upgrade(
    fence: &ClientCallFence,
    user_id: u64,
    unlocked_key: &UnlockedUserVaultKey,
    existing_envelope: Option<&UserVaultKeyEnvelope>,
    auth_bootstrap: Option<&PendingAuthVaultBootstrap>,
) -> Result<bool, String> {
    let Some(PendingAuthVaultBootstrap::SplitKeyV2 {
        split_kek,
        auth_salt_b64,
        kdf_params,
        legacy_upgrade_password: Some(old_pw),
        ..
    }) = auth_bootstrap
    else {
        return Ok(false);
    };

    if let Some(env) = existing_envelope {
        let needs_rewrap =
            env.kdf_alg != USER_VAULT_KDF_ALG_SPLIT_KEY_V2 || env.kdf_salt_b64 != *auth_salt_b64;
        if needs_rewrap {
            let new_env = UserVaultCrypto::rewrap_root_key_with_kek(
                user_id,
                unlocked_key,
                env,
                split_kek,
                auth_salt_b64,
                *kdf_params,
            )
            .map_err(|e| format!("Failed rewrapping vault root key to split_key_v2: {e}"))?;
            let dto = user_vault_envelope_to_proto(&new_env);
            fence
                .client
                .put_user_vault_envelope_with_token(&fence.token, fence.client_epoch, &dto)
                .await
                .map_err(|e| format!("Failed uploading upgraded split_key_v2 envelope: {e}"))?;
        }
    }

    let pw_clone = old_pw.clone();
    let salt_clone = auth_salt_b64.clone();
    let params_copy = *kdf_params;
    let bundle = tokio::task::spawn_blocking(move || {
        derive_split_key(pw_clone.as_str(), &salt_clone, &params_copy)
    })
    .await
    .map_err(|e| format!("Split-key derivation task error: {e}"))?
    .map_err(|e| format!("Split-key derivation error: {e}"))?;

    let mut req = UpgradeSplitKeyRequest {
        old_password: old_pw.as_str().to_string(),
        auth_salt_b64: bundle.auth_salt_b64.clone(),
        auth_verifier_b64: bundle.auth_verifier_b64.as_str().to_string(),
        kdf_params: Argon2KdfParamsDto {
            m_cost_kib: params_copy.m_cost_kib,
            t_cost: params_copy.t_cost,
            p_cost: params_copy.p_cost,
        },
    };
    let upgrade_res = fence
        .client
        .upgrade_split_key_with_token(&fence.token, fence.client_epoch, &req)
        .await;
    req.old_password.zeroize();
    req.auth_verifier_b64.zeroize();
    upgrade_res
        .map(|r| r.ok)
        .map_err(|e| format!("Silent split-key upgrade failed: {e}"))
}

impl AppShell {
    /// Attaches a `BotBrowserOrchestrator`, wires it into `local_fabushi` if present,
    /// rehydrates any active cards, and subscribes to `BotBrowserEvent`s.
    pub fn attach_bot_browser_orchestrator(
        &mut self,
        orchestrator: Arc<BotBrowserOrchestrator>,
        cx: &mut Context<Self>,
    ) {
        self.bot_browser.orchestrator = Some(Arc::clone(&orchestrator));
        orchestrator.set_origin_policy(Some(self.preferences.browser.to_origin_policy_config()));
        let harness = self.ensure_fabushi_harness();
        harness.attach_browser_orchestrator(Arc::clone(&orchestrator));
        self.bot_browser
            .browser_registry
            .set_orchestrator(Arc::clone(&orchestrator));
        let fp_runtime = if self.browser_workspace.is_some() {
            self.ensure_fingerprint_runtime(cx)
        } else {
            None
        };
        if let Some(ref host) = self.bot_browser.local_fabushi {
            host.set_bot_browser(Arc::clone(&orchestrator));
            host.attach_browser_orchestrator_to_workflows(Arc::clone(&orchestrator));
        }
        if let Some(ref bw) = self.browser_workspace {
            let fp_for_bw = fp_runtime.clone();
            bw.update(cx, |w, _| {
                if let Some((mgr, bridges, pool)) = fp_for_bw {
                    w.set_fingerprint_runtime(mgr, bridges, pool);
                }
                w.set_orchestrator(Arc::clone(&orchestrator));
            });
        }
        self.bot_browser.listener_generation = self.bot_browser.listener_generation.wrapping_add(1);
        let listener_gen = self.bot_browser.listener_generation;

        for card in orchestrator.list_cards_for_chat(None) {
            self.apply_bot_browser_event(BotBrowserEvent::UpsertCard(card), cx);
        }
        self.spawn_bot_browser_event_listener(orchestrator, listener_gen, cx);
        self.spawn_bot_browser_registry_listener(listener_gen, cx);
        self.sync_native_browser_backend_factory(cx);
        self.sync_desktop_ipc_browser_rpc();
        self.ensure_workflow_event_sink_and_scheduler(cx);
    }

    /// Wires (or refreshes) the live [`DesktopBrowserRpcAdapter`] on Desktop's `LocalIpcServer`
    /// so external `fabushi browser ...` CLI / MCP / agent plugins drive Desktop's running CEF
    /// engine, `BrowserSessionRegistry`, `ExtensionHub`, and `PageLedgerStore` TaskSpaces live.
    pub fn sync_desktop_ipc_browser_rpc(&mut self) {
        let Some(ipc_handler) = self.remote_host.ipc_handler.clone() else {
            return;
        };
        let harness = self.ensure_fabushi_harness();
        let data_dir = harness
            .bot_browser_dir(self.session_sync.user_id)
            .join("browser_rpc");
        let member_id = self
            .session_sync
            .user_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "local".to_string());
        let adapter = Arc::new(
            crate::views::app_shell::desktop_ipc_host::DesktopBrowserRpcAdapter::new(
                data_dir,
                member_id,
                Arc::clone(&self.bot_browser.browser_registry),
                self.bot_browser.cef_host.clone(),
                self.bot_browser.orchestrator.clone(),
                Some(Arc::clone(&self.bot_browser.extension_bridge.hub)),
            ),
        );
        ipc_handler.set_browser_rpc(Some(adapter));
    }

    /// Returns `true` when the active effective engine on this platform is macOS native `WKWebView`
    /// (explicit `"wkwebview"`/`"webkit"` preference, OR `"auto"` before CEF has finished installing).
    pub fn effective_prefers_native_wkwebview(&self) -> bool {
        let cef_installed = self
            .bot_browser
            .cef_host
            .as_ref()
            .is_some_and(|h| h.is_installed());
        matches!(
            crate::views::browser::BrowserEngineKind::from_preference_with_cef_available(
                &self.preferences.browser.preferred_engine,
                BrowserWorkspace::is_headless_or_offline_env(),
                cef_installed,
            ),
            crate::views::browser::BrowserEngineKind::WkWebView
        )
    }

    /// Synchronizes the macOS native `WKWebView` backend factory on `BrowserSessionRegistry` so
    /// AI browser tools share real Native WebKit tabs when Native WebKit is active, or cleanly
    /// use `BotBrowserOrchestrator` (CEF / Chrome CDP) when Chromium CEF is active (default).
    pub fn sync_native_browser_backend_factory(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            if self.effective_prefers_native_wkwebview()
                && !BrowserWorkspace::is_headless_or_offline_env()
            {
                if self.bot_browser.browser_registry.has_native_backend_factory() {
                    return;
                }
                let (req_tx, mut req_rx) = tokio::sync::mpsc::unbounded_channel::<(
                    String,
                    tokio::sync::oneshot::Sender<
                        Result<Arc<dyn bot_browser::BrowserSessionBackend>, String>,
                    >,
                )>();
                self.bot_browser.native_wkwebview_factory_generation =
                    self.bot_browser.native_wkwebview_factory_generation.wrapping_add(1);
                let expected_gen = self.bot_browser.native_wkwebview_factory_generation;
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    while let Some((session_id, reply_tx)) = req_rx.recv().await {
                        let res = weak.update(app, |shell, cx| {
                            if shell.bot_browser.native_wkwebview_factory_generation
                                != expected_gen
                            {
                                return Err("stale macOS Native WebKit factory".to_string());
                            }
                            if let Some(pid) = shell
                                .bot_browser
                                .browser_registry
                                .effective_tab_profile_id(
                                    &session_id,
                                    shell.bot_browser.orchestrator.as_ref(),
                                )
                            {
                                return Err(format!(
                                    "session `{session_id}` is bound to isolated fingerprint profile `{pid}` and cannot open on macOS WKWebView"
                                ));
                            }
                            let bw = shell.ensure_browser_workspace_background(cx);
                            bw.update(cx, |w, wcx| {
                                w.ensure_wkwebview_tab_for_bot_session(&session_id, wcx)
                            })
                        });
                        match res {
                            Ok(inner) => {
                                let _ = reply_tx.send(inner);
                            }
                            Err(_) => {
                                let _ = reply_tx
                                    .send(Err("AppShell dropped while creating WKWebView tab".to_string()));
                                break;
                            }
                        }
                    }
                })
                .detach();
                let factory: fabushi_agent::NativeBrowserBackendFactory =
                    Arc::new(
                        move |session_id: String,
                              _origin_hint: Option<bot_browser::NormalizedOrigin>| {
                            let req_tx = req_tx.clone();
                            Box::pin(async move {
                                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                                req_tx.send((session_id, reply_tx)).map_err(|_| {
                                    bot_browser::BotBrowserError::Unsupported(
                                        "macOS Native WebKit factory closed".to_string(),
                                    )
                                })?;
                                match tokio::time::timeout(
                                    std::time::Duration::from_secs(5),
                                    reply_rx,
                                )
                                .await
                                {
                                    Ok(Ok(Ok(backend))) => Ok(backend),
                                    Ok(Ok(Err(err))) => {
                                        Err(bot_browser::BotBrowserError::Unsupported(err))
                                    }
                                    Ok(Err(_)) => Err(bot_browser::BotBrowserError::Unsupported(
                                        "macOS Native WebKit tab creation cancelled".to_string(),
                                    )),
                                    Err(_) => Err(bot_browser::BotBrowserError::Unsupported(
                                        "macOS Native WebKit tab creation timed out".to_string(),
                                    )),
                                }
                            })
                        },
                    );
                self.bot_browser
                    .browser_registry
                    .set_native_backend_factory(Some(factory));

                // When WKWebView is only active as a temporary fallback while CEF prefetch
                // installs the Chromium sidecar in the background (`preferred_engine == "auto"`),
                // watch `cef_host.subscribe_state()` so the factory and workspace upgrade cleanly
                // to CEF the instant installation completes instead of staying stuck on WKWebView.
                let explicit_wk = matches!(
                    self.preferences
                        .browser
                        .preferred_engine
                        .trim()
                        .to_ascii_lowercase()
                        .as_str(),
                    "wkwebview" | "webkit" | "safari"
                );
                if !explicit_wk {
                    let cef_host = self.ensure_cef_host();
                    let mut state_rx = cef_host.subscribe_state();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        loop {
                            if cef_host.is_installed() {
                                let _ = weak.update(app, |shell, cx| {
                                    if shell.bot_browser.native_wkwebview_factory_generation
                                        != expected_gen
                                    {
                                        return;
                                    }
                                    shell.sync_native_browser_backend_factory(cx);
                                    if !shell.effective_prefers_native_wkwebview() {
                                        if let Some(ref bw) = shell.browser_workspace {
                                            bw.update(cx, |w, wcx| {
                                                w.set_engine_kind(
                                                    crate::views::browser::BrowserEngineKind::CefEngine,
                                                    wcx,
                                                );
                                            });
                                        }
                                        shell.sync_browser_settings_view(cx);
                                    }
                                });
                                break;
                            }
                            if state_rx.changed().await.is_err() {
                                break;
                            }
                            let still_current = weak
                                .read_with(app, |shell, _| {
                                    shell.bot_browser.native_wkwebview_factory_generation
                                        == expected_gen
                                })
                                .unwrap_or(false);
                            if !still_current {
                                break;
                            }
                        }
                    })
                    .detach();
                }
            } else {
                self.bot_browser.native_wkwebview_factory_generation =
                    self.bot_browser.native_wkwebview_factory_generation.wrapping_add(1);
                self.bot_browser
                    .browser_registry
                    .set_native_backend_factory(None);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = cx;
        }
    }

    /// Attaches an in-process `FabushiBotHost`, immediately wiring the unified `FabushiWorkflowService`,
    /// active `BotBrowserOrchestrator`, `CompositeDesktopPlatformImBridge` (`DesktopPlatformImBridge`
    /// for Fabushi Community + IM tools composed with `LocalDesktopMiniAppBridge` for FAMAP v1 WebMCP
    /// tools), and shared desktop `McpRegistry` (Marketplace connectors + MCP tools) if attached.
    pub fn attach_local_fabushi_host(&mut self, host: Arc<FabushiBotHost>) {
        let user_id_opt = self.session_sync.user_id.map(|u| u.to_string());
        let harness = self.ensure_fabushi_harness();
        if host.tool_approval_gate().is_none() {
            host.set_tool_approval_gate(Some(Arc::new(
                fabushi_agent::hermes::LiveToolApprovalGate::new(),
            )));
        }
        host.set_bot_policies(harness.bot_policies());
        host.set_activity_store(harness.activity_store());
        host.set_default_workflow_user_id(user_id_opt);
        host.set_browser_registry(Arc::clone(&self.bot_browser.browser_registry));
        host.set_mcp_registry(Arc::clone(&self.bot_browser.shared_mcp_registry));
        harness.spawn_cua_sidecar_probe_on(self.client.runtime().handle());
        let computer_provider = Arc::new(
            super::desktop_computer_provider::DesktopComputerCloudProvider::new(Arc::clone(
                &self.client,
            ))
            .with_bot_policies(harness.bot_policies())
            .with_computer_use_coordinator(harness.computer_use_coordinator()),
        );
        host.set_computer_provider(computer_provider);
        host.set_computer_use_coordinator(harness.computer_use_coordinator());
        // Auto-attaches live FabushiBotWorkflowAiDriver (backed by BotPolicyStore,
        // BotActivityStore, and Desktop's active user_id), FabushiBotWorkflowComputerBackend,
        // and FabushiBotWorkflowToolExecutor onto the canonical Desktop FabushiWorkflowService.
        host.set_workflow_service(harness.workflow_service());
        let _migrated_legacy_cron = host.migrate_legacy_cron_jobs_to_workflows();
        let im_bridge = Arc::new(
            super::desktop_platform_im_bridge::DesktopPlatformImBridge::new(
                Arc::clone(&self.client),
                Arc::clone(&self.bot_browser.platform_im_identities),
                None,
            ),
        );
        let miniapp_bridge = Arc::new(
            LocalDesktopMiniAppBridge::new_shared(Arc::clone(&self.miniapps.local_bridge_state))
                .with_client(Arc::clone(&self.client)),
        );
        host.set_platform_im_bridge(Arc::new(CompositeDesktopPlatformImBridge::new(
            im_bridge,
            miniapp_bridge,
        )));
        let fapp_host = self.ensure_fapp_host();
        let submission_service = Arc::new(fabushi_harness::apps::SubmissionService::new(
            Arc::clone(harness.state_db()),
            Arc::clone(harness.approvals()),
        ));
        let (studio_tx, _studio_rx) = tokio::sync::mpsc::unbounded_channel();
        let studio_bridge = Arc::new(
            super::desktop_miniapp_studio_bridge::DesktopMiniAppStudioBridge::new(
                submission_service,
                fapp_host,
                Arc::clone(&self.client),
                Arc::clone(&host),
                self.session_sync.user_id,
                studio_tx,
            ),
        );
        host.set_miniapp_studio_bridge(Arc::clone(&studio_bridge)
            as Arc<dyn fabushi_agent::hermes::MiniAppStudioHostBridge>);
        self.bot_browser.miniapp_studio_bridge = Some(studio_bridge);
        if let Some(ref orch) = self.bot_browser.orchestrator {
            harness.attach_browser_orchestrator(Arc::clone(orch));
            host.set_bot_browser(Arc::clone(orch));
            host.attach_browser_orchestrator_to_workflows(Arc::clone(orch));
        }
        if let Some(uid) = self.session_sync.user_id {
            let uid_str = uid.to_string();
            if !self.magpie_local.discovered_items.is_empty()
                && !has_usable_local_fabushi_provider_for_user(&host, Some(&uid_str))
            {
                hydrate_local_subscriptions_into_fabushi_for_user(
                    &host,
                    &self.magpie_local.discovered_items,
                    Some(&uid_str),
                );
                crate::views::app_shell::local_subscription_bridge::apply_local_subscription_health_to_fabushi_for_user(
                    &host,
                    &self.magpie_local.discovered_health,
                    Some(&uid_str),
                );
                self.bot_browser.hydrated_subscriptions_fingerprint = Some(
                    discovered_subscriptions_fingerprint(&self.magpie_local.discovered_items),
                );
            }
        }
        *self.bot_browser.shared_local_fabushi.write() = Some(Arc::clone(&host));
        self.sync_browser_subagent_preferences_to_host(&host);
        let harness_for_proactive = self.ensure_fabushi_harness();
        let feed_service = Arc::clone(harness_for_proactive.feed_service());
        let proactive_service = Arc::clone(harness_for_proactive.proactive_service());
        let probe_backend = Arc::new(
            fabushi_agent::proactive_driver::AgentProactiveProbeBackend::new(
                host.watch_runtime(),
            )
            .with_browser_registry(Arc::clone(&self.bot_browser.browser_registry)),
        );
        let mut turn_executor_builder =
            fabushi_agent::proactive_driver::AgentProactiveTurnExecutor::new(Arc::clone(
                &host,
            ));
        if let Some(uid) = self.session_sync.user_id {
            turn_executor_builder = turn_executor_builder.with_user_id(uid.to_string());
        }
        let turn_executor = Arc::new(turn_executor_builder);
        harness_for_proactive.set_proactive_probe_backend(probe_backend);
        harness_for_proactive.set_proactive_turn_executor(turn_executor);
        host.set_proactive_service(proactive_service);
        if let Err(err) =
            harness_for_proactive.start_proactive_scheduler(self.client.runtime().handle())
        {
            eprintln!(
                "[FabushiProactive] Failed to start proactive butler scheduler during local host attach: {err}"
            );
        }
        host.attach_feed_service(Arc::clone(&feed_service));
        let moment_cb = self.build_bot_moment_published_callback(Arc::clone(&feed_service));
        host.set_moment_published_callback(Some(moment_cb));
        self.bot_browser.local_fabushi = Some(host);
        self.sync_local_fabushi_provider_preferences();
    }

    /// Resolves the effective persisted [`fabushi_harness::security::BotRuntimePolicy`] for `bot_user_id`.
    /// Falls back to deriving initial defaults from cached bot summary / computer profile DTOs.
    pub fn resolve_effective_bot_runtime_policy(
        &mut self,
        bot_user_id: i64,
    ) -> fabushi_harness::security::BotRuntimePolicy {
        if let Some(persisted) = self
            .ensure_fabushi_harness()
            .bot_policies()
            .get_persisted(bot_user_id.max(0) as u64)
        {
            return persisted;
        }
        let mut policy = fabushi_harness::security::BotRuntimePolicy::default();
        if let Some(summary) = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|b| b.bot_user_id == bot_user_id)
        {
            policy.access_level =
                fabushi_harness::security::BotAccessLevel::parse(&summary.approval_mode);
        }
        if let Some(profile) = self.computers.bot_profiles.get(&(bot_user_id as u64)) {
            policy.computer_use = profile.approval_mode
                != fabushi_proto::computer_contracts::ComputerRunPolicy::Disabled;
            let instr = profile.persona_prompt.trim();
            if !instr.is_empty() {
                policy.persona_override = Some(instr.to_string());
            }
        }
        policy.normalize();
        policy
    }

    /// Applies `policy` immediately to the local `FabushiBotHost` engine(s) serving `bot_user_id`
    /// (including `core_engine` for `OFFICIAL_DEFAULT_BOT_USER_ID`).
    pub fn apply_bot_runtime_policy_to_local_host(
        &mut self,
        bot_user_id: i64,
        policy: &fabushi_harness::security::BotRuntimePolicy,
        reset_session_modes: bool,
    ) {
        let Some(host) = self.bot_browser.local_fabushi.clone() else {
            return;
        };
        let target_engine = if bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID {
            host.core_engine()
        } else {
            host.engine_for_bot(Some(bot_user_id))
        };
        let base_ws = target_engine.config().workspace_root.clone();
        if let Ok(mut sec) = target_engine.security().write() {
            sec.apply_bot_runtime_policy(&base_ws, policy, reset_session_modes);
        }
        for (bid_opt, engine) in host.all_engines() {
            let matches = bid_opt == Some(bot_user_id)
                || (bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID
                    && Arc::ptr_eq(&engine, &host.core_engine()));
            if matches && !Arc::ptr_eq(&engine, &target_engine) {
                let ws = engine.config().workspace_root.clone();
                if let Ok(mut sec) = engine.security().write() {
                    sec.apply_bot_runtime_policy(&ws, policy, reset_session_modes);
                }
            }
        }
    }

    /// Collects all local pending tool approval cards for `chat_id` (combining in-flight
    /// `LiveToolApprovalGate` entries with cached pending cards).
    pub fn collect_local_pending_tool_approvals_for_chat(
        &self,
        chat_id: u64,
    ) -> Vec<crate::components::tool_permission_dock::PendingToolApproval> {
        let mut out = self
            .bot_browser
            .pending_tool_approvals_by_chat
            .get(&chat_id)
            .cloned()
            .unwrap_or_default();
        if let Some(host) = self.bot_browser.local_fabushi.as_ref() {
            if let Some(gate) = host.tool_approval_gate() {
                for live in gate.list_pending(None, Some(chat_id as i64)) {
                    if out.iter().any(|existing| existing.id == live.approval_id) {
                        continue;
                    }
                    let tier =
                        crate::components::tool_permission_dock::ToolApprovalPolicyTier::from_policy_str(
                            &live.risk_level,
                        );
                    let summary = if live.reason.trim().is_empty() {
                        live.command.clone()
                    } else {
                        live.reason.clone()
                    };
                    out.push(
                        crate::components::tool_permission_dock::PendingToolApproval {
                            id: live.approval_id,
                            tool_name: live.tool_name,
                            summary,
                            arguments_preview: live.command.clone(),
                            risk_level: live.risk_level,
                            created_at: format_authoritative_timestamp(Some(live.created_at_ms)),
                            target: live.command,
                            cwd: live.cwd.unwrap_or_default(),
                            policy_tier: tier,
                        },
                    );
                }
            }
        }
        out
    }

    /// Surfaces an interactive `ToolPermissionDock` card immediately when a local `FabushiBotHost`
    /// tool call emits `HermesEvent::ApprovalRequired`.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_local_tool_approval_required(
        &mut self,
        chat_id: u64,
        thread_id: Option<String>,
        bot_user_id: i64,
        approval_id: String,
        session_id: String,
        tool_name: String,
        command: String,
        risk_level: String,
        reason: String,
        cx: &mut Context<Self>,
    ) {
        let tier =
            crate::components::tool_permission_dock::ToolApprovalPolicyTier::from_policy_str(
                &risk_level,
            );
        let summary = if reason.trim().is_empty() {
            command.clone()
        } else {
            reason
        };
        let pending = crate::components::tool_permission_dock::PendingToolApproval {
            id: approval_id.clone(),
            tool_name,
            summary,
            arguments_preview: command.clone(),
            risk_level,
            created_at: format_authoritative_timestamp(Some(chrono::Utc::now().timestamp_millis())),
            target: command,
            cwd: String::new(),
            policy_tier: tier,
        };
        let list = self
            .bot_browser
            .pending_tool_approvals_by_chat
            .entry(chat_id)
            .or_default();
        if let Some(existing) = list.iter_mut().find(|item| item.id == approval_id) {
            *existing = pending.clone();
        } else {
            list.push(pending.clone());
        }
        self.bot_browser.pending_tool_approval_meta.insert(
            approval_id,
            (chat_id, thread_id, bot_user_id, session_id),
        );
        self.sidebar.update(cx, |sb, sb_cx| {
            sb.set_bot_execution_state(chat_id, "waiting");
            sb_cx.notify();
        });
        let merged = self.collect_local_pending_tool_approvals_for_chat(chat_id);
        self.stage.update(cx, |st, st_cx| {
            if st.active_chat_id == Some(chat_id) {
                st.sync_pending_tool_approvals(merged);
                st_cx.notify();
            }
        });
        self.mirror_point_and_chat_approval_required(
            chat_id,
            &pending.id,
            &pending.tool_name,
            &pending.summary,
            &pending.risk_level,
        );
        cx.notify();
    }

    /// Prunes already-resolved live approvals for `chat_id` so finished/cancelled approvals never linger.
    pub fn prune_resolved_local_tool_approvals_for_chat(
        &mut self,
        chat_id: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.bot_browser.local_fabushi.as_ref() else {
            return;
        };
        let live_gate = host.tool_approval_gate();
        let all_engines = host.all_engines();
        let mut removed_ids = Vec::new();
        if let Some(list) = self.bot_browser.pending_tool_approvals_by_chat.get_mut(&chat_id) {
            list.retain(|item| {
                let in_live = live_gate
                    .as_ref()
                    .is_some_and(|g| g.contains_approval_id(&item.id));
                let in_queue = all_engines.iter().any(|(_, eng)| {
                    eng.security().read().ok().is_some_and(|sec| {
                        sec.approvals.pending.iter().any(|p| {
                            p.id == item.id
                                && p.status
                                    == fabushi_agent::hermes::security::ApprovalStatus::Pending
                        })
                    })
                });
                let keep = in_live || in_queue;
                if !keep {
                    removed_ids.push(item.id.clone());
                }
                keep
            });
            if list.is_empty() {
                self.bot_browser.pending_tool_approvals_by_chat.remove(&chat_id);
            }
        }
        for rid in &removed_ids {
            self.bot_browser.pending_tool_approval_meta.remove(rid);
        }
        if !removed_ids.is_empty() {
            let remaining = self.collect_local_pending_tool_approvals_for_chat(chat_id);
            self.stage.update(cx, |st, st_cx| {
                if st.active_chat_id == Some(chat_id) {
                    st.sync_pending_tool_approvals(remaining);
                    st_cx.notify();
                }
            });
        }
    }

    /// Resolves a local `FabushiBotHost` tool approval (either in-flight in `LiveToolApprovalGate`
    /// or post-turn in `SecurityEngine.approvals`). Returns `true` if handled locally.
    pub fn decide_local_tool_approval(
        &mut self,
        approval_id: &str,
        decision: crate::components::tool_permission_dock::ToolApprovalDecision,
        guidance: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = self.bot_browser.local_fabushi.clone() else {
            return false;
        };
        let action = match decision {
            crate::components::tool_permission_dock::ToolApprovalDecision::AllowOnce => {
                fabushi_agent::hermes::security::ApprovalDecisionAction::ApproveOnce
            }
            crate::components::tool_permission_dock::ToolApprovalDecision::AllowAlways => {
                fabushi_agent::hermes::security::ApprovalDecisionAction::ApprovePermanent
            }
            crate::components::tool_permission_dock::ToolApprovalDecision::Deny => {
                fabushi_agent::hermes::security::ApprovalDecisionAction::Deny
            }
        };

        let mut resolved_live = false;
        let mut resolved_post_turn = false;
        let mut meta = self
            .bot_browser
            .pending_tool_approval_meta
            .remove(approval_id);

        if let Some(gate) = host.tool_approval_gate() {
            if let Ok(live_meta) = gate.resolve(approval_id, action, guidance.clone()) {
                resolved_live = true;
                if meta.is_none() {
                    if let Some(cid) = live_meta.chat_id.filter(|&c| c > 0) {
                        meta = Some((
                            cid as u64,
                            None,
                            live_meta.bot_id.unwrap_or(OFFICIAL_DEFAULT_BOT_USER_ID),
                            live_meta.session_id,
                        ));
                    }
                }
            }
        }

        if !resolved_live {
            for (bid_opt, engine) in host.all_engines() {
                if let Ok(mut sec) = engine.security().write() {
                    if sec.approvals.pending.iter().any(|p| {
                        p.id == approval_id
                            && p.status
                                == fabushi_agent::hermes::security::ApprovalStatus::Pending
                    }) {
                        let _ = sec.approvals.decide(approval_id, action, "user");
                        resolved_post_turn = true;
                        if meta.is_none() {
                            if let Some(active_cid) = self.stage.read(cx).active_chat_id {
                                meta = Some((
                                    active_cid,
                                    None,
                                    bid_opt.unwrap_or(OFFICIAL_DEFAULT_BOT_USER_ID),
                                    String::new(),
                                ));
                            }
                        }
                        break;
                    }
                }
            }
        }

        if !resolved_live && !resolved_post_turn {
            return false;
        }

        let affected_chat_id = meta.as_ref().map(|(cid, _, _, _)| *cid).or_else(|| {
            self.bot_browser
                .pending_tool_approvals_by_chat
                .iter()
                .find_map(|(cid, list)| list.iter().any(|p| p.id == approval_id).then_some(*cid))
        });

        for list in self.bot_browser.pending_tool_approvals_by_chat.values_mut() {
            list.retain(|p| p.id != approval_id);
        }
        self.bot_browser
            .pending_tool_approvals_by_chat
            .retain(|_, list| !list.is_empty());
        self.mirror_point_and_chat_approval_resolved(approval_id);

        let lang = self.active_lang_id().to_string();
        let is_denied = matches!(
            decision,
            crate::components::tool_permission_dock::ToolApprovalDecision::Deny
        );
        let toast_msg = if is_denied {
            tr_str(&lang, "已拒绝该工具执行请求", "Tool execution denied").to_string()
        } else if resolved_live {
            tr_str(&lang, "已批准，正在继续执行…", "Approved — continuing execution…").to_string()
        } else {
            tr_str(&lang, "已批准，正在触发继续执行…", "Approved — resuming tool action…").to_string()
        };

        if let Some(cid) = affected_chat_id {
            let remaining = self.collect_local_pending_tool_approvals_for_chat(cid);
            let next_sidebar_state = if !remaining.is_empty() {
                "waiting"
            } else if resolved_live {
                "thinking"
            } else {
                "idle"
            };
            self.sidebar.update(cx, |sb, sb_cx| {
                sb.set_bot_execution_state(cid, next_sidebar_state);
                sb_cx.notify();
            });
            self.stage.update(cx, |st, st_cx| {
                if st.active_chat_id == Some(cid) {
                    st.sync_pending_tool_approvals(remaining);
                    st_cx.notify();
                }
            });
            self.show_chat_toast(cid, toast_msg, 2400, cx);

            // If the approval was decided post-turn (after a fallback prompt), kick off an
            // immediate continuation turn so the bot actually executes the newly authorized action.
            if resolved_post_turn && !is_denied {
                let (thread_opt, session_id_opt) = meta
                    .as_ref()
                    .map(|(_, tid, _, sid)| {
                        (
                            tid.clone(),
                            (!sid.trim().is_empty()).then(|| sid.clone()),
                        )
                    })
                    .unwrap_or((None, None));
                if !self.has_running_local_turn_in_thread(cid, thread_opt.as_deref()) {
                    if let Some(target) = self.resolve_fabushi_bot_target(cid, cx) {
                        let resume_prompt = if lang.starts_with("zh") {
                            "用户已在桌面端批准刚才挂起的权限请求，请立即重试并完成该操作，返回真实结果。".to_string()
                        } else {
                            "The user approved the pending permission request in Desktop. Please retry and complete the action now, returning the real output.".to_string()
                        };
                        self.spawn_local_fabushi_turn(
                            cid,
                            target,
                            session_id_opt,
                            resume_prompt,
                            cx,
                        );
                    }
                }
            }
        }
        cx.notify();
        true
    }

    /// Intercepts explicit human chat approval/denial replies (e.g. `"批准"`, `"同意"`, `"拒绝"`)
    /// when `chat_id` has a pending local tool approval or pending computer approval so replying
    /// in chat resolves the authorization directly instead of aborting the waiting turn.
    pub fn try_resolve_pending_tool_approval_from_chat_text(
        &mut self,
        chat_id: u64,
        _thread_id: Option<&str>,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((decision, guidance)) = parse_human_chat_approval_reply(text) else {
            return false;
        };

        // 1) Resolve latest pending local Hermes tool approval on this chat.
        let local_pending = self.collect_local_pending_tool_approvals_for_chat(chat_id);
        if let Some(latest) = local_pending.last() {
            let approval_id = latest.id.clone();
            if self.decide_local_tool_approval(&approval_id, decision, guidance, cx) {
                return true;
            }
        }

        // 2) Resolve latest pending local computer command approval for this bot chat (e.g. computer_exec).
        if !self.computers.pending_approvals.is_empty()
            && self.resolve_fabushi_bot_target(chat_id, cx).is_some()
        {
            let latest_cmd = self.computers.pending_approvals.last().cloned();
            if let Some(cmd) = latest_cmd {
                let approved = !matches!(
                    decision,
                    crate::components::tool_permission_dock::ToolApprovalDecision::Deny
                );
                let lang = self.active_lang_id().to_string();
                self.decide_pending_computer_approval(cmd.command_id, approved, cx);
                let toast = if approved {
                    tr_str(
                        &lang,
                        "已通过聊天批准本机执行请求，正在执行…",
                        "Approved local computer request from chat…",
                    )
                } else {
                    tr_str(
                        &lang,
                        "已通过聊天拒绝本机执行请求",
                        "Denied local computer request from chat",
                    )
                };
                self.show_chat_toast(chat_id, toast.to_string(), 2400, cx);
                return true;
            }
        }

        false
    }

    /// Builds a host callback that mirrors autonomous/tool-published bot Moments to
    /// `/api/v1/fabushi/moments` idempotently using the local post ID and reconciles the response.
    pub(crate) fn build_bot_moment_published_callback(
        &self,
        feed_service: Arc<fabushi_harness::feed::FabushiFeedService>,
    ) -> Arc<dyn Fn(fabushi_harness::FeedPost) + Send + Sync> {
        let client = Arc::clone(&self.client);
        let rt_handle = self.client.community().runtime_handle().clone();
        Arc::new(move |mut post: fabushi_harness::FeedPost| {
            if std::env::var_os("GPUI_OFFLINE_TEST").is_some() || client.token().is_none() {
                return;
            }
            let client_bg = Arc::clone(&client);
            let svc_bg = Arc::clone(&feed_service);
            rt_handle.spawn(async move {
                let local_id = post.id.clone();
                for m in &mut post.media {
                    if m.url.is_none() {
                        if let Some(ref lp) = m.local_path {
                            m.url =
                                crate::views::community::moments_sync::upload_local_image_for_moment(
                                    &client_bg, lp,
                                )
                                .await;
                        }
                    }
                }
                let uploaded_local_media = post.media.clone();
                let req =
                    crate::views::community::moments_sync::publish_request_from_feed_post(&post);
                match client_bg
                    .fabushi_moments_publish_with_id_with_active_token(Some(&local_id), &req)
                    .await
                {
                    Ok(resp) => {
                        let remote_post =
                            crate::views::community::moments_sync::feed_post_from_moment_dto(
                                resp.post,
                            );
                        let remote_id = remote_post.id.clone();
                        if !crate::views::community::moments_sync::reconcile_published_moment_in_store(
                            &svc_bg,
                            &local_id,
                            &uploaded_local_media,
                            remote_post,
                        ) {
                            let _ = client_bg
                                .fabushi_moments_delete_with_active_token(&remote_id)
                                .await;
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[FabushiMoments] Failed mirroring local bot moment {local_id} (archetype={:?}, coalesce_key={:?}) to /api/v1/fabushi/moments: {err}",
                            req.butler_archetype, req.coalesce_key
                        );
                    }
                }
            });
        })
    }

    /// Starts (idempotently) the GPUI foreground listener draining in-process Local Fabushi Bot
    /// WebMCP, human takeover, and headless WASM state-invalidation events into `AppShell`.
    pub fn ensure_local_webmcp_bridge_listener(&mut self, cx: &mut Context<Self>) {
        let fapp_host = self.ensure_fapp_host();
        let already_wired = {
            let mut guard = self.miniapps.local_bridge_state.write();
            guard.fapp_host = Some(Arc::clone(&fapp_host));
            guard.webmcp_tx.is_some()
                && guard.webmcp_cancel_tx.is_some()
                && guard.takeover_tx.is_some()
                && guard.state_invalidated_tx.is_some()
                && self.miniapps.local_webmcp_listener_generation > 0
        };
        if already_wired {
            return;
        }
        self.miniapps.local_webmcp_listener_generation = self
            .miniapps
            .local_webmcp_listener_generation
            .wrapping_add(1)
            .max(1);
        let expected_gen = self.miniapps.local_webmcp_listener_generation;

        let (webmcp_tx, mut webmcp_rx) = tokio::sync::mpsc::unbounded_channel::<(
            fabushi_proto::miniapp_contracts::MiniAppWebMcpCommand,
            tokio::sync::oneshot::Sender<
                fabushi_proto::miniapp_contracts::MiniAppWebMcpResponse,
            >,
        )>();
        let (webmcp_cancel_tx, mut webmcp_cancel_rx) =
            tokio::sync::mpsc::unbounded_channel::<String>();
        let (takeover_tx, mut takeover_rx) = tokio::sync::mpsc::unbounded_channel::<(
            fabushi_proto::miniapp_contracts::MiniAppWebMcpCommand,
            tokio::sync::oneshot::Sender<
                fabushi_proto::miniapp_contracts::MiniAppTakeoverEvent,
            >,
        )>();
        let (state_inv_tx, mut state_inv_rx) = tokio::sync::mpsc::unbounded_channel::<
            crate::views::app_shell::shell_state::LocalFappStateInvalidation,
        >();
        {
            let mut guard = self.miniapps.local_bridge_state.write();
            guard.fapp_host = Some(fapp_host);
            guard.webmcp_tx = Some(webmcp_tx);
            guard.webmcp_cancel_tx = Some(webmcp_cancel_tx);
            guard.takeover_tx = Some(takeover_tx);
            guard.state_invalidated_tx = Some(state_inv_tx);
        }

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some((cmd, resp_tx)) = webmcp_rx.recv().await {
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.miniapps.local_webmcp_listener_generation != expected_gen {
                            let _ = resp_tx.send(
                                fabushi_proto::miniapp_contracts::MiniAppWebMcpResponse {
                                    request_id: cmd.request_id,
                                    ok: false,
                                    error: Some("Desktop Mini App bridge session reset".into()),
                                    ..Default::default()
                                },
                            );
                            return false;
                        }
                        shell
                            .miniapps
                            .local_webmcp_waiters
                            .insert(cmd.request_id.clone(), resp_tx);
                        shell.launch_miniapp_for_webmcp(cmd, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some(cancelled_req_id) = webmcp_cancel_rx.recv().await {
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.miniapps.local_webmcp_listener_generation != expected_gen {
                            return false;
                        }
                        shell.miniapps.local_webmcp_waiters.remove(&cancelled_req_id);
                        shell
                            .miniapps
                            .pending_webmcp_commands
                            .retain(|c| c.request_id != cancelled_req_id);
                        if shell.miniapps.local_webmcp_waiters.is_empty() {
                            let is_user_takeover = shell
                                .miniapps
                                .floating_pip_status
                                .as_ref()
                                .is_some_and(|s| {
                                    matches!(
                                        s.mode,
                                        fabushi_proto::miniapp_contracts::MiniAppControlMode::UserTakeover
                                            | fabushi_proto::miniapp_contracts::MiniAppControlMode::WaitingForTakeover
                                    )
                                });
                            if !is_user_takeover {
                                if let Some(ref mut ps) = shell.miniapps.floating_pip_status {
                                    if ps.mode
                                        == fabushi_proto::miniapp_contracts::MiniAppControlMode::AiControlling
                                    {
                                        ps.mode = fabushi_proto::miniapp_contracts::MiniAppControlMode::Idle;
                                        ps.active_tool = None;
                                        ps.status_text = "小程序响应超时".to_string();
                                    }
                                }
                                let entities = shell.all_miniapp_entities();
                                for ov in entities {
                                    let should_clear = ov.read(cx).control_mode
                                        == fabushi_proto::miniapp_contracts::MiniAppControlMode::AiControlling;
                                    if should_clear {
                                        ov.update(cx, |w, wcx| {
                                            w.apply_control_status(
                                                fabushi_proto::miniapp_contracts::MiniAppControlMode::Idle,
                                                "小程序响应超时",
                                                None,
                                            );
                                            wcx.notify();
                                        });
                                    }
                                }
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some((cmd, resp_tx)) = takeover_rx.recv().await {
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.miniapps.local_webmcp_listener_generation != expected_gen {
                            return false;
                        }
                        let key = miniapp_cache_key(&cmd.bot_username, &cmd.short_name);
                        shell.miniapps.local_takeover_waiters.insert(key, resp_tx);
                        shell.launch_miniapp_for_webmcp(cmd, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some(evt) = state_inv_rx.recv().await {
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.miniapps.local_webmcp_listener_generation != expected_gen {
                            return false;
                        }
                        let _ = shell.notify_open_offline_fapp_state_invalidated(evt, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Attaches an in-process `FabushiBotHost` and immediately synchronizes it into any
    /// already-open `BrowserWorkspace` instance plus live Marketplace connectors, MCP tools,
    /// the unified background workflow scheduler, local autonomous Editorial Feed driver/listener,
    /// `DesktopPlatformImBridge`, and `DesktopMiniAppStudioBridge`.
    pub fn attach_local_fabushi_host_with_cx(
        &mut self,
        host: Arc<FabushiBotHost>,
        cx: &mut Context<Self>,
    ) {
        self.sync_desktop_platform_im_identities(cx);
        self.attach_local_fabushi_host(Arc::clone(&host));
        self.attach_desktop_platform_im_bridge_with_events(&host, cx);
        self.ensure_local_webmcp_bridge_listener(cx);
        self.sync_local_miniapp_bridge_snapshot(cx);
        self.ensure_feed_event_listener(cx);
        self.ensure_proactive_event_listener(cx);
        self.ensure_cua_stream_event_subscription(cx);
        if let Some(cw) = self.community_workspace.clone() {
            let harness_cw = self.ensure_fabushi_harness();
            let feed_service = Arc::clone(harness_cw.feed_service());
            let proactive_service = Arc::clone(harness_cw.proactive_service());
            let needs_attach = cw
                .read(cx)
                .feed_service
                .as_ref()
                .is_none_or(|cur| !Arc::ptr_eq(cur, &feed_service));
            let needs_proactive_attach = cw
                .read(cx)
                .proactive_service
                .as_ref()
                .is_none_or(|cur| !Arc::ptr_eq(cur, &proactive_service));
            cw.update(cx, |w, wcx| {
                if needs_attach {
                    w.attach_feed_service(feed_service, wcx);
                } else {
                    w.refresh_editorial_feed(wcx);
                }
                if needs_proactive_attach {
                    w.attach_proactive_service(proactive_service, wcx);
                } else {
                    w.refresh_butler_status(wcx);
                }
            });
        }
        self.attach_desktop_miniapp_studio_bridge_with_events(&host, cx);
        self.ensure_extension_bridge_started(cx);
        self.register_browser_origin_allow_always_persistence_hook(&host, cx);
        self.spawn_watch_runtime_listener(host, cx);
        self.ensure_workflow_event_sink_and_scheduler(cx);
        self.sync_local_workflows_to_tasks_workspace(cx);
        self.sync_local_fabushi_to_browser_workspace(cx);
        self.sync_marketplace_connections_to_local_fabushi(cx);
        self.background_sync_community_identities_for_bots(cx);
        let needs_server_sync = {
            let mp = &self.content_hub.read(cx).marketplace;
            !mp.server_synced && !mp.server_sync_loading
        };
        if needs_server_sync {
            self.refresh_marketplace_from_server(cx);
        }
        self.sync_discovered_subscriptions_to_local_fabushi_and_vault(cx);
        self.sync_active_bot_execution_hud_to_stage(cx);
    }

    /// Delivers a scheduled or chat-bound workflow completion, failure, or human-checkpoint notice
    /// directly into the target chat's message timeline, updates sidebar preview & unread count,
    /// and persists the message record to SQLite.
    #[allow(clippy::too_many_arguments)]
    fn deliver_workflow_event_to_chat(
        &mut self,
        owner_bot_id: Option<&str>,
        owner_user_id: Option<&str>,
        target_chat_id: Option<i64>,
        deliver_to_chat: bool,
        trigger_source: &str,
        message_text: String,
        bot_exec_state: &str,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if trigger_source.eq_ignore_ascii_case("dry_run") {
            return None;
        }
        let should_deliver =
            deliver_to_chat || (target_chat_id.is_some() && trigger_source == "schedule");
        if !should_deliver {
            return None;
        }
        // Fail-closed multi-account guard: never deliver another account's workflow into active chat.
        if let (Some(expected_uid), Some(active_uid)) = (
            owner_user_id.map(str::trim).filter(|s| !s.is_empty()),
            self.session_sync.user_id,
        ) {
            if expected_uid != active_uid.to_string() {
                return None;
            }
        }

        let matched_bot = owner_bot_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|bid| {
                let parsed_id = bid.parse::<i64>().ok();
                self.miniapps.fabushi_bots.iter().find(|fb| {
                    parsed_id == Some(fb.bot_user_id) || fb.agent_id.eq_ignore_ascii_case(bid)
                })
            })
            .cloned();

        let chat_id = target_chat_id
            .and_then(|cid| u64::try_from(cid).ok())
            .filter(|&cid| cid > 0)
            .or_else(|| {
                matched_bot
                    .as_ref()
                    .and_then(|fb| fb.companion_chat_id)
                    .and_then(|cid| u64::try_from(cid).ok())
                    .filter(|&cid| cid > 0)
            })
            .or_else(|| {
                resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                )
            })?;

        let (bot_user_id, sender_name) = if let Some(ref fb) = matched_bot {
            let name = if fb.display_name.trim().is_empty() {
                "Fabushi".to_string()
            } else {
                fb.display_name.trim().to_string()
            };
            (fb.bot_user_id, name)
        } else {
            let parsed_bot_id = owner_bot_id
                .and_then(|s| s.trim().parse::<i64>().ok())
                .filter(|&id| id > 0)
                .unwrap_or(OFFICIAL_DEFAULT_BOT_USER_ID);
            let name = self
                .sidebar
                .read(cx)
                .dialogs
                .iter()
                .find(|d| d.id == chat_id)
                .map(|d| d.peer_name.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Fabushi".to_string());
            (parsed_bot_id, name)
        };

        let initials = {
            let i = derive_initials(&sender_name);
            if i.is_empty() { "FB".to_string() } else { i }
        };
        let color = peer_avatar_color(bot_user_id.max(1) as u64);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let ts = format_authoritative_timestamp(Some(now_ms));
        let local_id = self.bot_browser.next_ephemeral_local_msg_id();
        let is_viewing_chat = self.stage.read(cx).active_chat_id == Some(chat_id);

        self.sidebar.update(cx, |sb, sb_cx| {
            sb.set_bot_execution_state(chat_id, bot_exec_state);
            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == chat_id) {
                d.last_message = super::shell_pts_updates::format_sidebar_preview(&message_text);
                d.timestamp = ts.clone();
                d.delivery_status = DialogDeliveryStatus::Read;
                if !is_viewing_chat {
                    d.unread_count = d.unread_count.saturating_add(1);
                }
            }
            sb_cx.notify();
        });

        let model = MessageItemModel {
            id: local_id,
            sender_id: bot_user_id.max(0) as u64,
            sender_name,
            avatar_initials: initials,
            avatar_color: color,
            direction: MessageDirection::Incoming,
            timestamp: ts,
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: message_text,
                is_edited: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        };
        let fallback_anchor = self.fallback_cached_remote_anchor(chat_id);
        let (anchor, created_ms) = self.stage.update(cx, |st, st_cx| {
            let anchor_pair =
                st.record_local_message_anchor_if_absent(chat_id, local_id, fallback_anchor, now_ms);
            st.message_meta.entry(local_id).or_default().timestamp_unix = now_ms / 1000;
            st.insert_local_main_chat_message(chat_id, model.clone());
            st_cx.notify();
            anchor_pair
        });
        self.persist_local_chat_message_record(chat_id, &model, anchor, created_ms);
        Some(chat_id)
    }

    /// Delivers a proactive butler chat message or actionable Intervention Card (with inline
    /// `bot_keyboard` CTA buttons) directly into the bound bot chat, updating sidebar preview,
    /// unread badge, and SQLite persistence.
    #[allow(clippy::too_many_arguments)]
    fn deliver_proactive_message_to_chat(
        &mut self,
        bot_id: &str,
        chat_id_hint: Option<&str>,
        message_text: String,
        bot_keyboard: Option<Vec<Vec<InlineKeyboardButton>>>,
        bot_exec_state: &str,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let trimmed_bot = bot_id.trim();
        let parsed_bot_id = trimmed_bot
            .strip_prefix("bot:")
            .or_else(|| trimmed_bot.strip_prefix("b:"))
            .unwrap_or(trimmed_bot)
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&id| id > 0);
        let matched_bot = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|fb| {
                parsed_bot_id == Some(fb.bot_user_id)
                    || (!trimmed_bot.is_empty() && fb.agent_id.eq_ignore_ascii_case(trimmed_bot))
            })
            .cloned();

        let parsed_hint_chat = chat_id_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|raw| {
                raw.strip_prefix("chat:")
                    .or_else(|| raw.strip_prefix("c:"))
                    .unwrap_or(raw)
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
            .filter(|&cid| cid > 0);

        let chat_id = parsed_hint_chat
            .or_else(|| {
                matched_bot
                    .as_ref()
                    .and_then(|fb| fb.companion_chat_id)
                    .and_then(|cid| u64::try_from(cid).ok())
                    .filter(|&cid| cid > 0)
            })
            .or_else(|| {
                let target_uid = parsed_bot_id
                    .or_else(|| matched_bot.as_ref().map(|b| b.bot_user_id))
                    .map(|id| id as u64)?;
                self.session_sync
                    .chat_peer_user_ids
                    .iter()
                    .find(|(_, pid)| **pid == target_uid)
                    .map(|(&cid, _)| cid)
            })
            .or_else(|| {
                resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                )
            })?;

        let (bot_user_id, sender_name) = if let Some(ref fb) = matched_bot {
            let name = if fb.display_name.trim().is_empty() {
                "Fabushi".to_string()
            } else {
                fb.display_name.trim().to_string()
            };
            (fb.bot_user_id, name)
        } else {
            let effective_bid = parsed_bot_id.unwrap_or(OFFICIAL_DEFAULT_BOT_USER_ID);
            let name = self
                .sidebar
                .read(cx)
                .dialogs
                .iter()
                .find(|d| d.id == chat_id)
                .map(|d| d.peer_name.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Fabushi".to_string());
            (effective_bid, name)
        };

        let initials = {
            let i = derive_initials(&sender_name);
            if i.is_empty() { "FB".to_string() } else { i }
        };
        let color = peer_avatar_color(bot_user_id.max(1) as u64);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let ts = format_authoritative_timestamp(Some(now_ms));
        let local_id = self.bot_browser.next_ephemeral_local_msg_id();
        let is_viewing_chat = self.stage.read(cx).active_chat_id == Some(chat_id);

        self.sidebar.update(cx, |sb, sb_cx| {
            sb.set_bot_execution_state(chat_id, bot_exec_state);
            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == chat_id) {
                d.last_message = super::shell_pts_updates::format_sidebar_preview(&message_text);
                d.timestamp = ts.clone();
                d.delivery_status = DialogDeliveryStatus::Read;
                if !is_viewing_chat {
                    d.unread_count = d.unread_count.saturating_add(1);
                }
            }
            sb_cx.notify();
        });

        let model = MessageItemModel {
            id: local_id,
            sender_id: bot_user_id.max(0) as u64,
            sender_name,
            avatar_initials: initials,
            avatar_color: color,
            direction: MessageDirection::Incoming,
            timestamp: ts,
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: message_text,
                is_edited: false,
            },
            bot_keyboard,
            is_pinned: false,
        };
        let fallback_anchor = self.fallback_cached_remote_anchor(chat_id);
        let (anchor, created_ms) = self.stage.update(cx, |st, st_cx| {
            let anchor_pair =
                st.record_local_message_anchor_if_absent(chat_id, local_id, fallback_anchor, now_ms);
            st.message_meta.entry(local_id).or_default().timestamp_unix = now_ms / 1000;
            st.insert_local_main_chat_message(chat_id, model.clone());
            st_cx.notify();
            anchor_pair
        });
        self.persist_local_chat_message_record(chat_id, &model, anchor, created_ms);
        Some(chat_id)
    }

    /// Subscribes idempotently to `FabushiProactiveService::subscribe()` from login boot so
    /// proactive butler chat messages, Intervention Cards (with inline CTAs), Living Moments
    /// updates, and commitment changes surface immediately without manually visiting Moments.
    pub fn ensure_proactive_event_listener(&mut self, cx: &mut Context<Self>) {
        if self.bot_browser.proactive_event_listener_running {
            return;
        }
        let harness = self.ensure_fabushi_harness();
        let proactive_service = Arc::clone(harness.proactive_service());
        let feed_service = Arc::clone(harness.feed_service());
        let mut rx = proactive_service.subscribe();

        self.bot_browser.proactive_event_listener_generation = self
            .bot_browser
            .proactive_event_listener_generation
            .wrapping_add(1)
            .max(1);
        self.bot_browser.proactive_event_listener_running = true;
        let listener_gen = self.bot_browser.proactive_event_listener_generation;

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                let evt = match rx.recv().await {
                    Ok(ev) => ev,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let keep = weak
                            .update(app, |shell, cx| {
                                if shell.bot_browser.proactive_event_listener_generation
                                    != listener_gen
                                {
                                    return false;
                                }
                                shell.sync_local_workflows_to_tasks_workspace(cx);
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| {
                                        w.refresh_editorial_feed(wcx);
                                        w.refresh_butler_status(wcx);
                                    });
                                }
                                true
                            })
                            .unwrap_or(false);
                        if !keep {
                            break;
                        }
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };

                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.bot_browser.proactive_event_listener_generation != listener_gen {
                            return false;
                        }
                        let is_zh = shell.active_lang_id().starts_with("zh");
                        match evt {
                            fabushi_harness::ProactiveEvent::ChatMessage {
                                commitment_id: _,
                                bot_id,
                                chat_id,
                                title,
                                body,
                                recommendation,
                                urgency: _,
                                created_at_ms: _,
                            } => {
                                let mut parts = Vec::new();
                                let clean_title = title.trim();
                                let clean_body = body.trim();
                                if !clean_title.is_empty() {
                                    parts.push(format!("✨ {clean_title}"));
                                }
                                if !clean_body.is_empty() {
                                    parts.push(clean_body.to_string());
                                }
                                if let Some(rec) = recommendation
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    parts.push(if is_zh {
                                        format!("建议：{rec}")
                                    } else {
                                        format!("Recommendation: {rec}")
                                    });
                                }
                                let text = parts.join("\n\n");
                                if !text.is_empty() {
                                    shell.deliver_proactive_message_to_chat(
                                        &bot_id,
                                        chat_id.as_deref(),
                                        text,
                                        None,
                                        "idle",
                                        cx,
                                    );
                                }
                                shell.sync_local_workflows_to_tasks_workspace(cx);
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| w.refresh_butler_status(wcx));
                                }
                            }
                            fabushi_harness::ProactiveEvent::InterventionCard {
                                commitment_id,
                                bot_id,
                                chat_id,
                                title,
                                last_verified_state,
                                reason,
                                recommendation,
                                actions,
                                created_at_ms: _,
                            } => {
                                let mut lines = vec![if is_zh {
                                    format!("⏸️ 需要你确认：{title}")
                                } else {
                                    format!("⏸️ Action needed: {title}")
                                }];
                                if !last_verified_state.trim().is_empty() {
                                    lines.push(if is_zh {
                                        format!("最后确认状态：{}", last_verified_state.trim())
                                    } else {
                                        format!("Last verified state: {}", last_verified_state.trim())
                                    });
                                }
                                if !reason.trim().is_empty()
                                    && reason.trim() != last_verified_state.trim()
                                {
                                    lines.push(if is_zh {
                                        format!("暂停原因：{}", reason.trim())
                                    } else {
                                        format!("Reason: {}", reason.trim())
                                    });
                                }
                                if !recommendation.trim().is_empty() {
                                    lines.push(if is_zh {
                                        format!("建议操作：{}", recommendation.trim())
                                    } else {
                                        format!("Recommendation: {}", recommendation.trim())
                                    });
                                }

                                let effective_actions = if actions.is_empty() {
                                    fabushi_harness::InterventionAction::default_reauth_actions(
                                        &commitment_id,
                                    )
                                } else {
                                    actions
                                };
                                let mut kb_rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
                                for chunk in effective_actions.chunks(2) {
                                    let row = chunk
                                        .iter()
                                        .map(|act| {
                                            let label = match act.action_kind.as_str() {
                                                "reauth_resume" => if is_zh {
                                                    "重新授权并继续".to_string()
                                                } else {
                                                    "Re-authorize & Resume".to_string()
                                                },
                                                "inspect_now" => if is_zh {
                                                    "立即查看".to_string()
                                                } else {
                                                    "Inspect Now".to_string()
                                                },
                                                "snooze_1h" => if is_zh {
                                                    "稍后提醒 1h".to_string()
                                                } else {
                                                    "Snooze 1h".to_string()
                                                },
                                                "cancel_watch" => if is_zh {
                                                    "取消跟进".to_string()
                                                } else {
                                                    "Cancel Watch".to_string()
                                                },
                                                _ => act.label.clone(),
                                            };
                                            InlineKeyboardButton {
                                                text: label,
                                                button_type: InlineButtonType::Callback(format!(
                                                    "fabushi_proactive:{}:{}",
                                                    act.action_kind, commitment_id
                                                )),
                                            }
                                        })
                                        .collect();
                                    kb_rows.push(row);
                                }

                                let delivered_cid = shell.deliver_proactive_message_to_chat(
                                    &bot_id,
                                    chat_id.as_deref(),
                                    lines.join("\n"),
                                    (!kb_rows.is_empty()).then_some(kb_rows),
                                    "waiting",
                                    cx,
                                );
                                if delivered_cid
                                    .is_none_or(|cid| shell.stage.read(cx).active_chat_id != Some(cid))
                                {
                                    let toast = if is_zh {
                                        format!("管家提示：{title} 需要你确认")
                                    } else {
                                        format!("Butler notice: {title} needs your input")
                                    };
                                    shell.show_non_chat_toast(toast, 3400, cx);
                                }
                                shell.sync_local_workflows_to_tasks_workspace(cx);
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| w.refresh_butler_status(wcx));
                                }
                            }
                            fabushi_harness::ProactiveEvent::MomentPublished {
                                post_id,
                                ..
                            } => {
                                if let Ok(Some(post)) = feed_service.get_post(&post_id) {
                                    let cb = shell.build_bot_moment_published_callback(Arc::clone(
                                        &feed_service,
                                    ));
                                    (cb)(post);
                                }
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| {
                                        w.refresh_editorial_feed(wcx);
                                        w.refresh_butler_status(wcx);
                                    });
                                }
                                if let Ok(snap) = feed_service.snapshot(1) {
                                    shell.set_community_unread_badge(
                                        snap.unread_count.min(u32::MAX as usize) as u32,
                                        cx,
                                    );
                                }
                            }
                            fabushi_harness::ProactiveEvent::CommitmentChanged { .. } => {
                                shell.sync_local_workflows_to_tasks_workspace(cx);
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| w.refresh_butler_status(wcx));
                                }
                            }
                            fabushi_harness::ProactiveEvent::BudgetExhausted {
                                bot_id,
                                day_key,
                                reason,
                            } => {
                                eprintln!(
                                    "[FabushiProactive] Daily budget ceiling reached (bot_id={bot_id}, day={day_key}): {reason}"
                                );
                                shell.sync_local_workflows_to_tasks_workspace(cx);
                                if let Some(cw) = shell.community_workspace.clone() {
                                    cw.update(cx, |w, wcx| w.refresh_butler_status(wcx));
                                }
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
            let _ = weak.update(app, |shell, _| {
                if shell.bot_browser.proactive_event_listener_generation == listener_gen {
                    shell.bot_browser.proactive_event_listener_running = false;
                }
            });
        })
        .detach();
    }

    /// Dispatches inline `bot_keyboard` CTA presses emitted by Proactive Intervention Cards
    /// (`fabushi_proactive:<action_kind>:<commitment_id>`).
    pub fn handle_proactive_callback_button(
        &mut self,
        cid: u64,
        msg_id: u64,
        payload: String,
        cx: &mut Context<Self>,
    ) {
        let Some((action_kind, raw_id)) = payload.split_once(':') else {
            return;
        };
        let action_kind = action_kind.trim().to_string();
        let commitment_id = raw_id.trim().to_string();
        if commitment_id.is_empty() {
            return;
        }
        let lang = self.active_lang_id().to_string();
        let is_zh = lang.starts_with("zh");
        let proactive_svc = Arc::clone(self.ensure_fabushi_harness().proactive_service());

        let clear_card_buttons = |shell: &mut Self, cx: &mut Context<Self>| {
            shell.stage.update(cx, |st, st_cx| {
                if let Some(m) = st.messages.iter_mut().find(|m| m.id == msg_id) {
                    m.bot_keyboard = None;
                }
                if let Some(hist) = st.chat_histories.get_mut(&cid) {
                    if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                        m.bot_keyboard = None;
                    }
                }
                st.row_heights_probe.borrow_mut().remove(&msg_id);
                st.row_height_cache.measured_heights.remove(&msg_id);
                st.row_height_cache.mark_dirty();
                st_cx.notify();
            });
        };

        match action_kind.as_str() {
            "snooze_1h" => {
                match proactive_svc.snooze_commitment(&commitment_id, 3_600) {
                    Ok(cmt) => {
                        let _ = proactive_svc.record_feedback(
                            &cmt.bot_id,
                            Some(&cmt.id),
                            None,
                            cmt.coalesce_key.as_deref(),
                            fabushi_harness::ProactiveFeedbackKind::Snoozed,
                            None,
                        );
                        clear_card_buttons(self, cx);
                        let msg = if is_zh {
                            format!("好的，已将「{}」延后 1 小时再提醒", cmt.title)
                        } else {
                            format!("Snoozed \"{}\" for 1 hour", cmt.title)
                        };
                        self.show_chat_toast(cid, msg, 2600, cx);
                    }
                    Err(err) => {
                        let msg = if is_zh {
                            format!("延后提醒失败：{err}")
                        } else {
                            format!("Failed to snooze: {err}")
                        };
                        self.show_chat_toast(cid, msg, 2600, cx);
                    }
                }
                self.sync_local_workflows_to_tasks_workspace(cx);
                if let Some(cw) = self.community_workspace.clone() {
                    cw.update(cx, |w, wcx| w.refresh_butler_status(wcx));
                }
            }
            "cancel_watch" => {
                match proactive_svc.cancel_commitment(&commitment_id) {
                    Ok(cmt) => {
                        let _ = proactive_svc.record_feedback(
                            &cmt.bot_id,
                            Some(&cmt.id),
                            None,
                            cmt.coalesce_key.as_deref(),
                            fabushi_harness::ProactiveFeedbackKind::Dismissed,
                            None,
                        );
                        clear_card_buttons(self, cx);
                        let msg = if is_zh {
                            format!("已取消跟进「{}」", cmt.title)
                        } else {
                            format!("Cancelled watch for \"{}\"", cmt.title)
                        };
                        self.show_chat_toast(cid, msg, 2600, cx);
                    }
                    Err(err) => {
                        let msg = if is_zh {
                            format!("取消跟进失败：{err}")
                        } else {
                            format!("Failed to cancel watch: {err}")
                        };
                        self.show_chat_toast(cid, msg, 2600, cx);
                    }
                }
                self.sync_local_workflows_to_tasks_workspace(cx);
                if let Some(cw) = self.community_workspace.clone() {
                    cw.update(cx, |w, wcx| w.refresh_butler_status(wcx));
                }
            }
            "reauth_resume" | "inspect_now" => {
                if action_kind == "inspect_now" && self.stage.read(cx).active_chat_id != Some(cid) {
                    self.open_or_select_chat(cid, None, true, cx);
                }
                let commitment_exists = proactive_svc
                    .get_commitment(&commitment_id)
                    .ok()
                    .flatten()
                    .is_some();
                if !commitment_exists {
                    // May correspond to a workflow checkpoint card emitted by `ingest_workflow_event`.
                    let wf_svc = self.ensure_fabushi_harness().workflow_service();
                    if let Ok(runs) = wf_svc.list_runs(Some(&commitment_id), 4) {
                        if let Some(paused) = runs.into_iter().find(|r| {
                            matches!(
                                r.status,
                                fabushi_harness::WorkflowRunStatus::PausedForTakeover
                                    | fabushi_harness::WorkflowRunStatus::PausedForApproval
                                    | fabushi_harness::WorkflowRunStatus::PausedForEvent
                            )
                        }) {
                            clear_card_buttons(self, cx);
                            self.spawn_local_workflow_checkpoint_resume(
                                paused.run_id,
                                commitment_id,
                                cx,
                            );
                            return;
                        }
                    }
                    let msg = if is_zh {
                        "该跟进项已关闭或已处理完毕".to_string()
                    } else {
                        "This commitment is already resolved or closed".to_string()
                    };
                    self.show_chat_toast(cid, msg, 2400, cx);
                    return;
                }

                let start_toast = if action_kind == "reauth_resume" {
                    tr_str(&lang, "正在重新检测授权状态并恢复跟进…", "Checking auth and resuming watch…")
                } else {
                    tr_str(&lang, "正在立即检查最新状态…", "Inspecting latest status…")
                };
                self.show_chat_toast(cid, start_toast.to_string(), 2200, cx);
                let rt_handle = self.client.runtime().handle().clone();
                let cid_eval = commitment_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let (tx, rx) = futures::channel::oneshot::channel();
                    rt_handle.spawn(async move {
                        let res = proactive_svc.evaluate_commitment_now(&cid_eval).await;
                        let _ = tx.send(res);
                    });
                    let Ok(eval_res) = rx.await else {
                        return;
                    };
                    let _ = weak.update(app, |shell, cx| {
                        shell.sync_local_workflows_to_tasks_workspace(cx);
                        if let Some(cw) = shell.community_workspace.clone() {
                            cw.update(cx, |w, wcx| w.refresh_butler_status(wcx));
                        }
                        match eval_res {
                            Ok(report) => {
                                if report.commitment.status
                                    != fabushi_harness::CommitmentStatus::WaitingUser
                                {
                                    shell.stage.update(cx, |st, st_cx| {
                                        if let Some(m) =
                                            st.messages.iter_mut().find(|m| m.id == msg_id)
                                        {
                                            m.bot_keyboard = None;
                                        }
                                        if let Some(hist) = st.chat_histories.get_mut(&cid) {
                                            if let Some(m) =
                                                hist.iter_mut().find(|m| m.id == msg_id)
                                            {
                                                m.bot_keyboard = None;
                                            }
                                        }
                                        st.row_heights_probe.borrow_mut().remove(&msg_id);
                                        st.row_height_cache.measured_heights.remove(&msg_id);
                                        st.row_height_cache.mark_dirty();
                                        st_cx.notify();
                                    });
                                }
                                let summary = report
                                    .commitment
                                    .last_summary
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(&report.outcome_kind);
                                let toast = if is_zh {
                                    format!("检查完成（{}）：{summary}", report.commitment.status.as_str())
                                } else {
                                    format!("Checked ({}): {summary}", report.commitment.status.as_str())
                                };
                                shell.show_chat_toast(cid, toast, 3000, cx);
                            }
                            Err(err) => {
                                let toast = if is_zh {
                                    format!("重新检查失败：{err}")
                                } else {
                                    format!("Re-check failed: {err}")
                                };
                                shell.show_chat_toast(cid, toast, 3000, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            _ => {}
        }
    }

    /// Binds a live Desktop [`fabushi_harness::workflows::WorkflowEventSink`] onto
    /// `FabushiLocalHarness` and starts the background reactive `FabushiScheduler` idempotently.
    pub fn ensure_workflow_event_sink_and_scheduler(&mut self, cx: &mut Context<Self>) {
        struct ChannelWorkflowEventSink {
            tx: tokio::sync::mpsc::UnboundedSender<fabushi_harness::WorkflowRuntimeEvent>,
        }
        impl fabushi_harness::WorkflowEventSink for ChannelWorkflowEventSink {
            fn on_event(&self, event: fabushi_harness::WorkflowRuntimeEvent) {
                let _ = self.tx.send(event);
            }
        }

        let harness = self.ensure_fabushi_harness();
        if !harness.has_event_sink() {
            let (tx, mut rx) =
                tokio::sync::mpsc::unbounded_channel::<fabushi_harness::WorkflowRuntimeEvent>();
            harness.set_event_sink(Arc::new(ChannelWorkflowEventSink { tx }));
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                while let Some(event) = rx.recv().await {
                    let keep_going = weak
                        .update(app, |shell, cx| {
                            let is_zh = shell.active_lang_id().starts_with("zh");
                            let proactive_channel = shell
                                .ensure_fabushi_harness()
                                .proactive_service()
                                .ingest_workflow_event(&event)
                                .ok();
                            let proactive_handled_chat = matches!(
                                proactive_channel,
                                Some(
                                    fabushi_harness::DeliveryChannel::ProactiveChat
                                        | fabushi_harness::DeliveryChannel::InterventionCard
                                )
                            );
                            match event {
                                fabushi_harness::WorkflowRuntimeEvent::RunCompleted {
                                    workflow_id,
                                    workflow_name,
                                    owner_bot_id,
                                    owner_user_id,
                                    target_chat_id,
                                    deliver_to_chat,
                                    trigger_source,
                                    output_summary,
                                    report,
                                } => {
                                    let ran_at_ms =
                                        report.finished_at_ms.unwrap_or(report.started_at_ms);
                                    let activity_summary = extract_workflow_run_summary(&report);
                                    let token_tag = if report.llm_tokens_used == 0 {
                                        "0 Token".to_string()
                                    } else {
                                        format!("{} Token", report.llm_tokens_used)
                                    };
                                    let meta = format!(
                                        "{} · {} · {}ms",
                                        report.runtime, token_tag, report.duration_ms
                                    );
                                    let clean_output = output_summary.trim();
                                    let rich_summary = if clean_output.is_empty()
                                        || clean_output.starts_with(&report.runtime)
                                    {
                                        meta.clone()
                                    } else {
                                        format!("{meta} · {clean_output}")
                                    };

                                    let chat_body = if is_zh {
                                        let header = if trigger_source == "schedule" {
                                            format!(
                                                "⏰ 定时工作流「{workflow_name}」已完成（{token_tag} · {}ms）",
                                                report.duration_ms
                                            )
                                        } else {
                                            format!(
                                                "✅ 工作流「{workflow_name}」已完成（{token_tag} · {}ms）",
                                                report.duration_ms
                                            )
                                        };
                                        if clean_output.is_empty()
                                            || clean_output.starts_with(&report.runtime)
                                        {
                                            header
                                        } else {
                                            format!("{header}\n\n{clean_output}")
                                        }
                                    } else {
                                        let header = if trigger_source == "schedule" {
                                            format!(
                                                "⏰ Scheduled workflow \"{workflow_name}\" completed ({token_tag} · {}ms)",
                                                report.duration_ms
                                            )
                                        } else {
                                            format!(
                                                "✅ Workflow \"{workflow_name}\" completed ({token_tag} · {}ms)",
                                                report.duration_ms
                                            )
                                        };
                                        if clean_output.is_empty()
                                            || clean_output.starts_with(&report.runtime)
                                        {
                                            header
                                        } else {
                                            format!("{header}\n\n{clean_output}")
                                        }
                                    };
                                    if !report.dry_run && !proactive_handled_chat {
                                        shell.deliver_workflow_event_to_chat(
                                            owner_bot_id.as_deref(),
                                            owner_user_id.as_deref(),
                                            target_chat_id,
                                            deliver_to_chat,
                                            &trigger_source,
                                            chat_body,
                                            "idle",
                                            cx,
                                        );
                                    }

                                    shell.tasks_workspace.update(cx, |w, w_cx| {
                                        w.record_cron_history(
                                            crate::views::global_tasks_workspace::CronHistoryEntry {
                                                job_id: workflow_id.clone(),
                                                job_name: workflow_name.clone(),
                                                status: "completed".to_string(),
                                                summary: rich_summary.clone(),
                                                ran_at_ms,
                                            },
                                        );
                                        w_cx.notify();
                                    });
                                    let active_bot = shell.active_fabushi_bot_for_fusion(cx);
                                    let target_bot_id = resolve_workflow_target_bot_id(
                                        shell,
                                        active_bot.as_ref(),
                                        &workflow_id,
                                        owner_bot_id,
                                    );
                                    if let Some(ref bid) = target_bot_id {
                                        let store = shell.ensure_fabushi_harness().activity_store();
                                        record_workflow_run_activity_topic(
                                            &store,
                                            bid,
                                            &workflow_id,
                                            &workflow_name,
                                            &activity_summary,
                                            BotActivityStatus::Completed,
                                            &report,
                                            is_zh,
                                        );
                                    }
                                    shell.sync_local_workflows_to_tasks_workspace(cx);
                                    if active_bot.as_ref().is_some_and(|fab| {
                                        target_bot_id
                                            .as_deref()
                                            .is_none_or(|bid| active_bot_matches_target(fab, bid))
                                    }) {
                                        shell.refresh_active_bot_fusion_snapshot(cx);
                                    }
                                    let toast = if is_zh {
                                        format!("定时工作流已完成：{workflow_name} ({token_tag})")
                                    } else {
                                        format!(
                                            "Scheduled workflow completed: {workflow_name} ({token_tag})"
                                        )
                                    };
                                    shell.show_non_chat_toast(toast, 2600, cx);
                                }
                                fabushi_harness::WorkflowRuntimeEvent::RunFailed {
                                    workflow_id,
                                    workflow_name,
                                    owner_bot_id,
                                    owner_user_id,
                                    target_chat_id,
                                    deliver_to_chat,
                                    trigger_source,
                                    output_summary,
                                    report,
                                } => {
                                    let ran_at_ms =
                                        report.finished_at_ms.unwrap_or(report.started_at_ms);
                                    let err_txt = if !output_summary.trim().is_empty() {
                                        output_summary.trim().to_string()
                                    } else {
                                        report
                                            .error
                                            .clone()
                                            .unwrap_or_else(|| "Execution failed".to_string())
                                    };
                                    let chat_body = if is_zh {
                                        format!(
                                            "⚠️ 定时工作流「{workflow_name}」执行失败\n\n{err_txt}"
                                        )
                                    } else {
                                        format!(
                                            "⚠️ Scheduled workflow \"{workflow_name}\" failed\n\n{err_txt}"
                                        )
                                    };
                                    if !report.dry_run && !proactive_handled_chat {
                                        shell.deliver_workflow_event_to_chat(
                                            owner_bot_id.as_deref(),
                                            owner_user_id.as_deref(),
                                            target_chat_id,
                                            deliver_to_chat,
                                            &trigger_source,
                                            chat_body,
                                            "failed",
                                            cx,
                                        );
                                    }

                                    shell.tasks_workspace.update(cx, |w, w_cx| {
                                        w.record_cron_history(
                                            crate::views::global_tasks_workspace::CronHistoryEntry {
                                                job_id: workflow_id.clone(),
                                                job_name: workflow_name.clone(),
                                                status: "failed".to_string(),
                                                summary: err_txt.clone(),
                                                ran_at_ms,
                                            },
                                        );
                                        w_cx.notify();
                                    });
                                    let active_bot = shell.active_fabushi_bot_for_fusion(cx);
                                    let target_bot_id = resolve_workflow_target_bot_id(
                                        shell,
                                        active_bot.as_ref(),
                                        &workflow_id,
                                        owner_bot_id,
                                    );
                                    if let Some(ref bid) = target_bot_id {
                                        let store = shell.ensure_fabushi_harness().activity_store();
                                        record_workflow_run_activity_topic(
                                            &store,
                                            bid,
                                            &workflow_id,
                                            &workflow_name,
                                            &err_txt,
                                            BotActivityStatus::Failed,
                                            &report,
                                            is_zh,
                                        );
                                    }
                                    shell.sync_local_workflows_to_tasks_workspace(cx);
                                    if active_bot.as_ref().is_some_and(|fab| {
                                        target_bot_id
                                            .as_deref()
                                            .is_none_or(|bid| active_bot_matches_target(fab, bid))
                                    }) {
                                        shell.refresh_active_bot_fusion_snapshot(cx);
                                    }
                                    let toast = if is_zh {
                                        format!("工作流执行失败 ({workflow_name})：{err_txt}")
                                    } else {
                                        format!("Workflow failed ({workflow_name}): {err_txt}")
                                    };
                                    shell.show_non_chat_toast(toast, 3400, cx);
                                }
                                fabushi_harness::WorkflowRuntimeEvent::CheckpointRequired {
                                    workflow_id,
                                    workflow_name,
                                    owner_bot_id,
                                    owner_user_id,
                                    target_chat_id,
                                    deliver_to_chat,
                                    trigger_source,
                                    output_summary: _,
                                    run_id,
                                    status,
                                    reason,
                                    page_url,
                                    screenshot_path,
                                } => {
                                    let detail = match page_url {
                                        Some(ref url) if !url.trim().is_empty() => {
                                            format!("{reason} ({url}) [run={run_id}]")
                                        }
                                        _ => format!("{reason} [run={run_id}]"),
                                    };
                                    let now_ms = chrono::Utc::now().timestamp_millis();
                                    let mut chat_lines = vec![if is_zh {
                                        format!("⏸️ 工作流「{workflow_name}」需要人工接管 / 审批")
                                    } else {
                                        format!(
                                            "⏸️ Workflow \"{workflow_name}\" requires human takeover / approval"
                                        )
                                    }];
                                    chat_lines.push(reason.clone());
                                    if let Some(ref url) = page_url {
                                        if !url.trim().is_empty() {
                                            chat_lines.push(format!("URL: {url}"));
                                        }
                                    }
                                    if let Some(ref shot) = screenshot_path {
                                        if !shot.trim().is_empty() {
                                            chat_lines.push(format!("Screenshot: {shot}"));
                                        }
                                    }
                                    chat_lines.push(if is_zh {
                                        format!(
                                            "请在「任务 → 定时与心跳」中点击「继续执行」恢复运行（run={run_id}）。"
                                        )
                                    } else {
                                        format!(
                                            "Open Tasks -> Cron & Heartbeat and click Resume to continue (run={run_id})."
                                        )
                                    });
                                    if !proactive_handled_chat {
                                        shell.deliver_workflow_event_to_chat(
                                            owner_bot_id.as_deref(),
                                            owner_user_id.as_deref(),
                                            target_chat_id,
                                            deliver_to_chat,
                                            &trigger_source,
                                            chat_lines.join("\n"),
                                            "waiting",
                                            cx,
                                        );
                                    }

                                    shell.tasks_workspace.update(cx, |w, w_cx| {
                                        w.record_cron_history(
                                            crate::views::global_tasks_workspace::CronHistoryEntry {
                                                job_id: workflow_id.clone(),
                                                job_name: workflow_name.clone(),
                                                status: status.as_str().to_string(),
                                                summary: detail.clone(),
                                                ran_at_ms: now_ms,
                                            },
                                        );
                                        w_cx.notify();
                                    });
                                    let active_bot = shell.active_fabushi_bot_for_fusion(cx);
                                    let target_bot_id = resolve_workflow_target_bot_id(
                                        shell,
                                        active_bot.as_ref(),
                                        &workflow_id,
                                        owner_bot_id,
                                    );
                                    if let Some(ref bid) = target_bot_id {
                                        let store = shell.ensure_fabushi_harness().activity_store();
                                        let topic_id = format!("wfrun:{run_id}");
                                        let _ = store.upsert_topic(UpsertBotActivityTopicInput {
                                            topic_id: topic_id.clone(),
                                            bot_id: bid.clone(),
                                            kind: BotActivityKind::Checkpoint,
                                            title: workflow_name.clone(),
                                            summary: reason.clone(),
                                            status: BotActivityStatus::Paused,
                                            is_scheduled: true,
                                            source_ref: Some(workflow_id.clone()),
                                            created_at_ms: Some(now_ms),
                                            updated_at_ms: Some(now_ms),
                                        });
                                        let _ = store.record(RecordBotActivityInput {
                                            bot_id: bid.clone(),
                                            kind: BotActivityKind::Checkpoint,
                                            title: if is_zh {
                                                "等待人工确认 / 接管".to_string()
                                            } else {
                                                "Awaiting human input / approval".to_string()
                                            },
                                            detail: detail.clone(),
                                            status: BotActivityStatus::Paused,
                                            source_ref: Some(workflow_id.clone()),
                                            topic_id: Some(topic_id),
                                            created_at_ms: Some(now_ms),
                                        });
                                    }
                                    shell.sync_local_workflows_to_tasks_workspace(cx);
                                    if active_bot.as_ref().is_some_and(|fab| {
                                        target_bot_id
                                            .as_deref()
                                            .is_none_or(|bid| active_bot_matches_target(fab, bid))
                                    }) {
                                        shell.refresh_active_bot_fusion_snapshot(cx);
                                    }
                                    let toast = if is_zh {
                                        format!("工作流需要人工接管 ({workflow_name})：{reason}")
                                    } else {
                                        format!(
                                            "Workflow needs human takeover ({workflow_name}): {reason}"
                                        )
                                    };
                                    shell.show_non_chat_toast(toast, 4000, cx);
                                }
                            }
                            cx.notify();
                        })
                        .is_ok();
                    if !keep_going {
                        break;
                    }
                }
            })
            .detach();
        }
        harness.spawn_cua_sidecar_probe_on(self.client.runtime().handle());
        let _ = harness.start_workflow_scheduler_on(self.client.runtime().handle());
    }

    /// Wires `DesktopPlatformImBridge` with an unbounded UI event channel onto `host` (composed with
    /// `LocalDesktopMiniAppBridge` via `CompositeDesktopPlatformImBridge`) so every community
    /// post/comment/vote emitted by a local desktop bot immediately refreshes `CommunityWorkspace`
    /// and unread badges while keeping live FAMAP v1 WebMCP tool dispatch active.
    pub fn attach_desktop_platform_im_bridge_with_events(
        &mut self,
        host: &Arc<FabushiBotHost>,
        cx: &mut Context<Self>,
    ) {
        self.bot_browser.platform_im_event_listener_generation = self
            .bot_browser
            .platform_im_event_listener_generation
            .wrapping_add(1);
        let expected_gen = self.bot_browser.platform_im_event_listener_generation;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<
            super::desktop_platform_im_bridge::DesktopCommunityBridgeEvent,
        >();
        let im_bridge = Arc::new(
            super::desktop_platform_im_bridge::DesktopPlatformImBridge::new(
                Arc::clone(&self.client),
                Arc::clone(&self.bot_browser.platform_im_identities),
                Some(tx),
            ),
        );
        let miniapp_bridge = Arc::new(
            LocalDesktopMiniAppBridge::new_shared(Arc::clone(&self.miniapps.local_bridge_state))
                .with_client(Arc::clone(&self.client)),
        );
        let bridge = Arc::new(CompositeDesktopPlatformImBridge::new(
            im_bridge,
            miniapp_bridge,
        ));
        host.set_platform_im_bridge(bridge);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some(ev) = rx.recv().await {
                let keep_running = weak
                    .update(app, |shell, cx| {
                        if shell.bot_browser.platform_im_event_listener_generation != expected_gen {
                            return false;
                        }
                        shell.handle_community_ws_event(
                            ev.event_kind,
                            ev.community_id,
                            ev.post_id,
                            ev.comment_id,
                            ev.actor_id,
                            ev.payload_json,
                            ev.timestamp_ms,
                            cx,
                        );
                        true
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        })
        .detach();
    }

    /// Returns the single shared Layer-1 [`fabushi_harness::apps::SubmissionService`] backed by
    /// `FabushiLocalHarness` (`FabushiStateDb` + `ApprovalLedger`), reusing the active
    /// `DesktopMiniAppStudioBridge`'s instance when attached so Chat Bots and Desktop UI share
    /// identical SQLite drafts and single-use `ApproveOnce` quota consent records.
    pub fn ensure_miniapp_submission_service(
        &mut self,
    ) -> Arc<fabushi_harness::apps::SubmissionService> {
        if let Some(ref bridge) = self.bot_browser.miniapp_studio_bridge {
            return fabushi_agent::hermes::MiniAppStudioHostBridge::submission_service(
                bridge.as_ref(),
            );
        }
        let harness = self.ensure_fabushi_harness();
        Arc::new(fabushi_harness::apps::SubmissionService::new(
            Arc::clone(harness.state_db()),
            Arc::clone(harness.approvals()),
        ))
    }


    /// Resolves the active pending human AI-review quota confirmation prompt (if any), recording
    /// value-bound `ApproveOnce` in `ApprovalLedger` when `approved == true`.
    pub fn resolve_pending_miniapp_review_consent(
        &mut self,
        approved: bool,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let Some(pending) = self.bot_browser.miniapp_studio_pending_consent.take() else {
            return Ok(false);
        };
        let res = if let Some(ref bridge) = self.bot_browser.miniapp_studio_bridge {
            bridge.confirm_and_resolve_consent(&pending, approved)
        } else {
            let Some(tx) = pending.reply.lock().take() else {
                cx.notify();
                return Ok(false);
            };
            if tx.is_closed() {
                cx.notify();
                return Ok(false);
            }
            if approved {
                let svc = self.ensure_miniapp_submission_service();
                let session =
                    fabushi_agent::hermes::review_consent_session_id(&pending.draft_id);
                svc.confirm_review_consent(
                    &session,
                    &pending.draft_id,
                    &pending.draft.content_sha256,
                )
                .map_err(|e| e.to_string())?;
            }
            Ok(tx.send(approved).is_ok())
        };
        cx.notify();
        res
    }

    /// Wires [`super::desktop_miniapp_studio_bridge::DesktopMiniAppStudioBridge`] with a live
    /// unbounded UI event channel onto `host` so Chat Bots can inspect websites, scaffold & live
    /// preview `.fapp` apps, trigger explicit-consent local AI review, and publish directly to
    /// the Official Fabushi App Store with instant Desktop UI synchronization.
    pub fn attach_desktop_miniapp_studio_bridge_with_events(
        &mut self,
        host: &Arc<FabushiBotHost>,
        cx: &mut Context<Self>,
    ) {
        self.bot_browser.miniapp_studio_event_listener_generation = self
            .bot_browser
            .miniapp_studio_event_listener_generation
            .wrapping_add(1);
        let expected_gen = self.bot_browser.miniapp_studio_event_listener_generation;
        let submission_service = self.ensure_miniapp_submission_service();
        let fapp_host = self.ensure_fapp_host();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<
            super::desktop_miniapp_studio_bridge::DesktopMiniAppStudioEvent,
        >();
        let bridge = Arc::new(
            super::desktop_miniapp_studio_bridge::DesktopMiniAppStudioBridge::new(
                submission_service,
                fapp_host,
                Arc::clone(&self.client),
                Arc::clone(host),
                self.session_sync.user_id,
                tx,
            ),
        );
        host.set_miniapp_studio_bridge(
            Arc::clone(&bridge) as Arc<dyn fabushi_agent::hermes::MiniAppStudioHostBridge>
        );
        self.bot_browser.miniapp_studio_bridge = Some(bridge);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some(ev) = rx.recv().await {
                let keep_running = weak
                    .update(app, |shell, cx| {
                        if shell.bot_browser.miniapp_studio_event_listener_generation
                            != expected_gen
                        {
                            return false;
                        }
                        shell.handle_miniapp_studio_event(ev, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        })
        .detach();
    }

    /// Applies one live [`super::desktop_miniapp_studio_bridge::DesktopMiniAppStudioEvent`] onto
    /// `AppShell` (opens live previews, renders inline chat authorization cards, streams live
    /// review progress into chat, and refreshes the Official App Store catalog on publish).
    pub fn handle_miniapp_studio_event(
        &mut self,
        event: super::desktop_miniapp_studio_bridge::DesktopMiniAppStudioEvent,
        cx: &mut Context<Self>,
    ) {
        use super::desktop_miniapp_studio_bridge::DesktopMiniAppStudioEvent;
        match event {
            DesktopMiniAppStudioEvent::ConsentRequested {
                draft_id,
                draft,
                provider,
                chat_id,
                auto_publish,
                reply,
            } => {
                self.handle_miniapp_consent_requested_in_chat(
                    draft_id,
                    draft,
                    provider,
                    chat_id,
                    auto_publish,
                    reply,
                    cx,
                );
            }
            DesktopMiniAppStudioEvent::ReviewProgress {
                chat_id,
                draft_id,
                event,
            } => {
                if self.bot_browser.miniapp_studio_recent_progress.len() >= 64 {
                    self.bot_browser.miniapp_studio_recent_progress.remove(0);
                }
                self.bot_browser
                    .miniapp_studio_recent_progress
                    .push((draft_id.clone(), event.clone()));
                self.handle_miniapp_review_progress_in_chat(chat_id, &draft_id, event, cx);
                cx.notify();
            }
            DesktopMiniAppStudioEvent::PreviewLaunched { app_id, .. } => {
                self.sync_fapp_contributions(cx);
                let _ = self.launch_installed_fapp_offline_with_reload(&app_id, true, cx);
                cx.notify();
            }
            DesktopMiniAppStudioEvent::StorePublished { response } => {
                self.handle_miniapp_store_published_in_chat(&response, cx);
                self.bot_browser.miniapp_studio_last_published = Some(response);
                self.bot_browser.miniapp_studio_submissions_dirty = true;
                self.sync_fapp_contributions(cx);
                self.refresh_content_hub_catalog(crate::views::ContentHubSection::AppStore, cx);
                cx.notify();
            }
            DesktopMiniAppStudioEvent::SubmissionsChanged => {
                self.bot_browser.miniapp_studio_submissions_dirty = true;
                self.refresh_content_hub_catalog(crate::views::ContentHubSection::AppStore, cx);
                cx.notify();
            }
        }
    }

    /// Synchronizes `BrowserPreferences` (subagent-only mode, domain allow/block/loopback policy,
    /// and dedicated subagent model) into `host` and the attached `BotBrowserOrchestrator`.
    pub fn sync_browser_subagent_preferences_to_host(&self, host: &FabushiBotHost) {
        let policy = self.preferences.browser.to_origin_policy_config();
        host.set_browser_subagent_only_mode(true);
        host.set_browser_origin_policy(policy.clone());
        host.set_browser_subagent_model(self.preferences.browser.browser_subagent_model.clone());
        if let Some(ref orch) = self.bot_browser.orchestrator {
            orch.set_origin_policy(Some(policy));
        }
    }

    /// Synchronizes `BrowserPreferences` into the currently attached `local_fabushi` host (if any).
    pub fn sync_browser_subagent_preferences_to_active_host(&self) {
        if let Some(ref host) = self.bot_browser.local_fabushi {
            self.sync_browser_subagent_preferences_to_host(host);
        } else if let Some(ref orch) = self.bot_browser.orchestrator {
            orch.set_origin_policy(Some(self.preferences.browser.to_origin_policy_config()));
        }
    }

    /// Persists a permanently approved domain rule into `AppPreferences`, hot-syncs the policy
    /// back into `local_fabushi` / `orchestrator`, and refreshes `Settings > Browser`.
    /// Idempotently skips duplicate disk writes when the normalized rule is already persisted.
    pub fn persist_allowed_browser_origin_rule(
        &mut self,
        rule: &str,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let normalized = browser_policy::normalize_origin_rule(rule)?;
        let already_synced = self
            .preferences
            .browser
            .agent_allowed_origins
            .iter()
            .any(|r| r == &normalized)
            && !self
                .preferences
                .browser
                .agent_blocked_origins
                .iter()
                .any(|r| r == &normalized);
        if !already_synced {
            let rule_to_add = normalized.clone();
            self.update_preferences(cx, |p| {
                let _ = p.browser.add_allowed_origin(&rule_to_add);
            });
        }
        self.sync_browser_subagent_preferences_to_active_host();
        self.sync_desktop_origin_policy_to_extension();
        self.sync_browser_settings_view(cx);
        Ok(normalized)
    }

    /// Registers `local_fabushi.register_origin_allow_always_callback` so clicking
    /// "永久加入白名单" (`AllowAlways`) from any surface routes to the single main-thread
    /// `AppShell` preferences writer (avoiding cross-thread read-modify-write lost updates and
    /// duplicate disk writes). Only falls back to locked direct file persistence if the UI shell
    /// receiver has already been dropped.
    pub fn register_browser_origin_allow_always_persistence_hook(
        &mut self,
        host: &Arc<FabushiBotHost>,
        cx: &mut Context<Self>,
    ) {
        self.bot_browser.allow_always_listener_generation = self
            .bot_browser
            .allow_always_listener_generation
            .wrapping_add(1);
        let expected_gen = self.bot_browser.allow_always_listener_generation;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let prefs_dir = self.preferences_dir.clone();
        host.register_origin_allow_always_callback(Arc::new(move |rule: &str| {
            if tx.send(rule.to_string()).is_err() {
                let _ = persist_allow_always_origin_to_preferences_dir(&prefs_dir, rule);
            }
        }));
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some(rule) = rx.recv().await {
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.bot_browser.allow_always_listener_generation != expected_gen {
                            return false;
                        }
                        let _ = shell.persist_allowed_browser_origin_rule(&rule, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Subscribes to `WatchRuntime` broadcast events so background tasks stream live status/output
    /// into the Antigravity-style bottom bar/popover & right split panel, and automatically wake
    /// sleeping bots when observed processes, browser pages, files, or timers finish or fail.
    pub fn spawn_watch_runtime_listener(
        &mut self,
        host: Arc<FabushiBotHost>,
        cx: &mut Context<Self>,
    ) {
        self.bot_browser.watch_listener_generation =
            self.bot_browser.watch_listener_generation.wrapping_add(1);
        let expected_gen = self.bot_browser.watch_listener_generation;
        self.bot_browser.background_watch_tasks =
            host.watch_runtime().list_tasks(None, None, false);
        if self.bot_browser.selected_background_task_id.is_none() {
            self.bot_browser.selected_background_task_id = self
                .bot_browser
                .background_watch_tasks
                .first()
                .map(|t| t.watch_id.clone());
        }
        let mut rx = host.subscribe_watch_events();
        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                loop {
                    match rx.recv().await {
                        Ok(ev) => {
                            let keep_running = weak_shell
                                .update(app, |shell, cx| {
                                    if shell.bot_browser.watch_listener_generation != expected_gen {
                                        return false;
                                    }
                                    shell.apply_watch_runtime_event(ev, cx);
                                    true
                                })
                                .unwrap_or(false);
                            if !keep_running {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            let keep_running = weak_shell
                                .update(app, |shell, cx| {
                                    if shell.bot_browser.watch_listener_generation != expected_gen {
                                        return false;
                                    }
                                    if let Some(ref h) = shell.bot_browser.local_fabushi {
                                        shell.bot_browser.background_watch_tasks =
                                            h.watch_runtime().list_tasks(None, None, false);
                                        cx.notify();
                                    }
                                    true
                                })
                                .unwrap_or(false);
                            if !keep_running {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            },
        )
        .detach();
    }

    pub fn apply_watch_runtime_event(&mut self, event: WatchRuntimeEvent, cx: &mut Context<Self>) {
        let is_zh = self.active_lang_id().starts_with("zh");
        match event {
            WatchRuntimeEvent::TaskUpdated(task) => {
                let watch_id = task.watch_id.clone();
                let passive_finished = !task.is_active() && !task.auto_wake;
                let passive_failed = matches!(
                    task.status,
                    WatchTaskStatus::AnomalyDetected | WatchTaskStatus::TimedOut
                );
                let passive_summary = task.wakeup_summary.clone();
                let passive_chat = task.chat_id.filter(|&c| c > 0).map(|c| c as u64);
                if let Some(existing) = self
                    .bot_browser
                    .background_watch_tasks
                    .iter_mut()
                    .find(|t| t.watch_id == watch_id)
                {
                    *existing = task;
                } else {
                    self.bot_browser.background_watch_tasks.insert(0, task);
                    if self.bot_browser.background_watch_tasks.len() > 48 {
                        self.bot_browser.background_watch_tasks.truncate(48);
                    }
                }
                if self.bot_browser.selected_background_task_id.is_none() {
                    self.bot_browser.selected_background_task_id = Some(watch_id.clone());
                }
                if passive_finished {
                    if let Some((bid, tid, wchat)) =
                        self.bot_browser.watch_activity_topics.remove(&watch_id)
                    {
                        self.finalize_activity_topic_if_orphaned(
                            &bid,
                            &tid,
                            if passive_failed {
                                BotActivityStatus::Failed
                            } else {
                                BotActivityStatus::Completed
                            },
                            passive_summary.as_deref(),
                            cx,
                        );
                        self.clear_sleeping_chat_indicators_if_idle(wchat, cx);
                    } else if let Some(cid) = passive_chat {
                        self.clear_sleeping_chat_indicators_if_idle(cid, cx);
                    }
                }
                cx.notify();
            }
            WatchRuntimeEvent::TaskOutputAppended {
                watch_id,
                new_lines,
                status_note,
                updated_at_ms,
            } => {
                if let Some(task) = self
                    .bot_browser
                    .background_watch_tasks
                    .iter_mut()
                    .find(|t| t.watch_id == watch_id)
                {
                    if !new_lines.is_empty() {
                        task.output_lines.extend(new_lines);
                        if task.output_lines.len() > 2_000 {
                            let overflow = task.output_lines.len() - 2_000;
                            task.output_lines.drain(0..overflow);
                        }
                    }
                    if let Some(note) = status_note {
                        task.last_status_note = note;
                    }
                    task.updated_at_ms = updated_at_ms;
                    cx.notify();
                }
            }
            WatchRuntimeEvent::TaskCancelled { watch_id } => {
                let mut cancelled_chat: Option<u64> = None;
                if let Some(task) = self
                    .bot_browser
                    .background_watch_tasks
                    .iter_mut()
                    .find(|t| t.watch_id == watch_id)
                {
                    task.status = WatchTaskStatus::Cancelled;
                    task.finished_at_ms = Some(chrono::Utc::now().timestamp_millis());
                    cancelled_chat = task.chat_id.filter(|&c| c > 0).map(|c| c as u64);
                }
                if let Some((bid, tid, wchat)) =
                    self.bot_browser.watch_activity_topics.remove(&watch_id)
                {
                    self.finalize_activity_topic_if_orphaned(
                        &bid,
                        &tid,
                        BotActivityStatus::Completed,
                        Some(if is_zh {
                            "已取消后台监听"
                        } else {
                            "Background watch cancelled"
                        }),
                        cx,
                    );
                    self.clear_sleeping_chat_indicators_if_idle(wchat, cx);
                } else if let Some(cid) = cancelled_chat {
                    self.clear_sleeping_chat_indicators_if_idle(cid, cx);
                }
                cx.notify();
            }
            WatchRuntimeEvent::TaskWoken(wakeup) => {
                if let Some(task) = self
                    .bot_browser
                    .background_watch_tasks
                    .iter_mut()
                    .find(|t| t.watch_id == wakeup.watch_id)
                {
                    task.wakeup_reason = Some(wakeup.reason);
                    task.wakeup_summary = Some(wakeup.summary.clone());
                    if task.status.is_active() {
                        task.status = match wakeup.reason {
                            WakeupReason::BrowserAnomaly | WakeupReason::Stalled => {
                                WatchTaskStatus::AnomalyDetected
                            }
                            WakeupReason::TimedOut => WatchTaskStatus::TimedOut,
                            _ => WatchTaskStatus::Completed,
                        };
                    }
                    task.finished_at_ms = Some(chrono::Utc::now().timestamp_millis());
                }
                self.handle_watch_wakeup_event(wakeup, cx);
                cx.notify();
            }
        }
    }

    /// Returns `true` if `topic_id` still has a live active `WatchRuntime` observer or a queued
    /// reactive wake-up waiting to resume it.
    pub(crate) fn has_live_watch_for_topic(&self, topic_id: &str) -> bool {
        let watch_rt = self
            .bot_browser
            .local_fabushi
            .as_ref()
            .map(|h| h.watch_runtime());
        for (wid, (_, tid, _)) in &self.bot_browser.watch_activity_topics {
            if tid != topic_id {
                continue;
            }
            if watch_rt
                .as_ref()
                .is_some_and(|rt| rt.get_task(wid).is_some_and(|t| t.is_active()))
            {
                return true;
            }
            if self
                .bot_browser
                .pending_watch_wakeups
                .values()
                .any(|q| q.iter().any(|w| w.watch_id == *wid))
            {
                return true;
            }
        }
        false
    }

    /// Returns `true` if `chat_id` currently has any live active `WatchRuntime` watch or queued
    /// reactive wake-up.
    pub(crate) fn has_live_watch_for_chat(&self, chat_id: u64) -> bool {
        if self
            .bot_browser
            .pending_watch_wakeups
            .get(&chat_id)
            .is_some_and(|q| !q.is_empty())
        {
            return true;
        }
        self.bot_browser
            .local_fabushi
            .as_ref()
            .is_some_and(|h| !h.watch_runtime().list_tasks(Some(chat_id as i64), None, true).is_empty())
    }

    /// Resets sidebar `"waiting"` and stage `"sleeping"` indicators back to `"idle"` once a chat
    /// has neither an active local turn nor any remaining live background watch.
    pub(crate) fn clear_sleeping_chat_indicators_if_idle(
        &mut self,
        chat_id: u64,
        cx: &mut Context<Self>,
    ) {
        if self.has_running_local_turn(chat_id) || self.has_live_watch_for_chat(chat_id) {
            return;
        }
        self.sidebar.update(cx, |sb, sb_cx| {
            if sb
                .bot_execution_states
                .get(&chat_id)
                .is_some_and(|st| st == "waiting")
            {
                sb.set_bot_execution_state(chat_id, "idle");
                sb_cx.notify();
            }
        });
        self.stage.update(cx, |st, st_cx| {
            if st.is_viewing_thread(chat_id, None) && st.bot_activity_state == "sleeping" {
                st.set_bot_activity("idle", None);
                st_cx.notify();
            }
        });
    }

    /// Finalizes `(bot_id, topic_id)` in SQLite `BotActivityStore` if no live local turn and no
    /// live background watch still owns `topic_id`, refreshing the active fusion snapshot on change.
    pub(crate) fn finalize_activity_topic_if_orphaned(
        &mut self,
        bot_id: &str,
        topic_id: &str,
        final_status: BotActivityStatus,
        summary_override: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if bot_id.trim().is_empty() || topic_id.trim().is_empty() {
            return;
        }
        if self.has_live_watch_for_topic(topic_id) {
            return;
        }
        let still_owned_by_turn = {
            let active_turns = self.bot_browser.active_local_turns.lock();
            let latest_seqs = self.bot_browser.latest_turn_seq_by_chat.lock();
            let topics = self.bot_browser.active_local_turn_topics.lock();
            topics.iter().any(|(key, (seq, _, tid))| {
                tid == topic_id
                    && latest_seqs.get(key).copied() == Some(*seq)
                    && !active_turns
                        .get(key)
                        .is_some_and(|(aseq, handle)| *aseq == *seq && handle.is_finished())
            })
        };
        if still_owned_by_turn {
            return;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let store = self.ensure_fabushi_harness().activity_store();
        let changed = store
            .finalize_topic_if_active(bot_id, topic_id, final_status, summary_override, now_ms)
            .unwrap_or(false);
        if changed
            && self
                .active_fabushi_bot_for_fusion(cx)
                .is_some_and(|fab| active_bot_matches_target(&fab, bot_id))
        {
            self.refresh_active_bot_fusion_snapshot(cx);
        }
    }

    /// Returns the authoritative set of `topic_id`s currently backed by a live local turn, an
    /// active `WatchRuntime` task (or queued wake-up), or an actively running durable workflow run
    /// for `bot_id`.
    pub(crate) fn collect_live_activity_topic_ids_for_bot(
        &self,
        bot_id: &str,
    ) -> std::collections::HashSet<String> {
        let mut live = std::collections::HashSet::new();
        let target_bot = bot_id.trim();
        if target_bot.is_empty() {
            return live;
        }

        // 1. Live in-flight local chat turns (pruning finished JoinHandles and superseded seqs).
        {
            let mut active_turns = self.bot_browser.active_local_turns.lock();
            let finished_keys: Vec<LocalTurnKey> = active_turns
                .iter()
                .filter(|(_, (_, h))| h.is_finished())
                .map(|(k, _)| k.clone())
                .collect();
            for k in finished_keys {
                active_turns.remove(&k);
            }
            let latest_seqs = self.bot_browser.latest_turn_seq_by_chat.lock();
            let mut turn_topics = self.bot_browser.active_local_turn_topics.lock();
            turn_topics.retain(|key, (seq, _, _)| {
                latest_seqs.get(key).copied() == Some(*seq)
                    && !active_turns
                        .get(key)
                        .is_some_and(|(aseq, h)| *aseq == *seq && h.is_finished())
            });
            for (_, bid, tid) in turn_topics.values() {
                if bid == target_bot {
                    live.insert(tid.clone());
                }
            }
        }

        // 2. Live active WatchRuntime watches and queued reactive wake-ups.
        let watch_rt = self
            .bot_browser
            .local_fabushi
            .as_ref()
            .map(|h| h.watch_runtime());
        for (wid, (bid, tid, _)) in &self.bot_browser.watch_activity_topics {
            if bid != target_bot {
                continue;
            }
            let is_active_watch = watch_rt
                .as_ref()
                .is_some_and(|rt| rt.get_task(wid).is_some_and(|t| t.is_active()));
            let is_queued_wakeup = self
                .bot_browser
                .pending_watch_wakeups
                .values()
                .any(|q| q.iter().any(|w| w.watch_id == *wid));
            if is_active_watch || is_queued_wakeup {
                live.insert(tid.clone());
            }
        }

        // 3. Actively running Layer-1 durable workflow runs.
        if let Some(ref harness) = self.fabushi_harness {
            if let Ok(runs) = harness.workflow_service().list_runs(None, 50) {
                for run in runs {
                    if run.status == fabushi_harness::WorkflowRunStatus::Running {
                        live.insert(format!("wfrun:{}", run.run_id));
                    }
                }
            }
        }

        live
    }

    /// Dispatches a reactive wake-up event directly back into the sleeping bot (or queues it
    /// if a turn is currently running on the same chat) with a hard safety cap against runaway loops.
    pub fn handle_watch_wakeup_event(&mut self, wakeup: WakeupEvent, cx: &mut Context<Self>) {
        let Some(chat_id) = wakeup
            .chat_id
            .filter(|&cid| cid > 0)
            .map(|cid| cid as u64)
            .or_else(|| {
                resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                )
            })
        else {
            if let Some((bid, tid, wchat)) = self
                .bot_browser
                .watch_activity_topics
                .remove(&wakeup.watch_id)
            {
                self.finalize_activity_topic_if_orphaned(
                    &bid,
                    &tid,
                    if wakeup.reason.is_anomaly_or_timeout() {
                        BotActivityStatus::Failed
                    } else {
                        BotActivityStatus::Completed
                    },
                    Some(&wakeup.summary),
                    cx,
                );
                self.clear_sleeping_chat_indicators_if_idle(wchat, cx);
            }
            return;
        };

        let is_busy = self.has_running_local_turn_in_thread(chat_id, None);
        if is_busy {
            let queue = self
                .bot_browser
                .pending_watch_wakeups
                .entry(chat_id)
                .or_default();
            if queue.len() < 8 {
                queue.push_back(wakeup);
            } else if let Some((bid, tid, _)) = self
                .bot_browser
                .watch_activity_topics
                .remove(&wakeup.watch_id)
            {
                self.finalize_activity_topic_if_orphaned(
                    &bid,
                    &tid,
                    if wakeup.reason.is_anomaly_or_timeout() {
                        BotActivityStatus::Failed
                    } else {
                        BotActivityStatus::Completed
                    },
                    Some(&wakeup.summary),
                    cx,
                );
            }
            return;
        }

        let linked_topic = self
            .bot_browser
            .watch_activity_topics
            .remove(&wakeup.watch_id);

        let current_count = self
            .bot_browser
            .consecutive_auto_wakeups
            .get(&chat_id)
            .copied()
            .unwrap_or(0);
        if current_count >= MAX_CONSECUTIVE_AUTO_WAKEUPS {
            let lang = self.active_lang_id();
            let limit_msg = tr_str(
                lang,
                "已达到连续自动唤醒次数上限，等待你的下一步指令",
                "Automatic wake-up safety limit reached; awaiting your input",
            )
            .to_string();
            if let Some((bid, tid, _)) = linked_topic {
                self.finalize_activity_topic_if_orphaned(
                    &bid,
                    &tid,
                    BotActivityStatus::Paused,
                    Some(&limit_msg),
                    cx,
                );
            }
            self.clear_sleeping_chat_indicators_if_idle(chat_id, cx);
            self.show_toast(limit_msg, 3200, cx);
            return;
        }

        let target = self.resolve_fabushi_bot_target(chat_id, cx).or_else(|| {
            if !self.can_run_local_fabushi_turn(cx) {
                return None;
            }
            let bot_uid = wakeup.bot_id.unwrap_or(OFFICIAL_DEFAULT_BOT_USER_ID);
            let display = self
                .miniapps
                .fabushi_bots
                .iter()
                .find(|fb| fb.bot_user_id == bot_uid)
                .map(|fb| {
                    if fb.display_name.trim().is_empty() {
                        fb.username.clone()
                    } else {
                        fb.display_name.clone()
                    }
                })
                .unwrap_or_else(|| "Fabushi".to_string());
            Some(LocalFabushiBotTarget {
                bot_user_id: bot_uid,
                display_name: display,
                provision_spec: None,
            })
        });
        let Some(target) = target else {
            if let Some((bid, tid, _)) = linked_topic {
                self.finalize_activity_topic_if_orphaned(
                    &bid,
                    &tid,
                    if wakeup.reason.is_anomaly_or_timeout() {
                        BotActivityStatus::Failed
                    } else {
                        BotActivityStatus::Completed
                    },
                    Some(&wakeup.summary),
                    cx,
                );
            }
            self.clear_sleeping_chat_indicators_if_idle(chat_id, cx);
            return;
        };

        self.bot_browser
            .consecutive_auto_wakeups
            .insert(chat_id, current_count.saturating_add(1));
        let lang = self.active_lang_id();
        let toast_msg = if wakeup.reason.is_anomaly_or_timeout() {
            if lang.starts_with("zh") {
                format!("检测到「{}」异常，正在自动唤醒助手处理…", wakeup.title)
            } else {
                format!("Issue detected in '{}'; waking assistant…", wakeup.title)
            }
        } else if lang.starts_with("zh") {
            format!("后台任务「{}」已就绪，正在自动唤醒助手…", wakeup.title)
        } else {
            format!("Task '{}' ready; waking assistant…", wakeup.title)
        };
        self.show_toast(toast_msg, 2400, cx);

        let prompt = wakeup.build_wakeup_prompt();
        let resume_topic = linked_topic.map(|(bid, tid, _)| (bid, tid, wakeup.summary.clone()));
        let _ = self.spawn_local_fabushi_turn_internal(
            chat_id,
            None,
            target,
            None,
            prompt,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            resume_topic,
            cx,
        );
    }

    /// Returns `true` if `(chat_id, thread_id)` currently has a live, unfinished local Fabushi bot
    /// turn, pruning any stale already-finished `JoinHandle` entry automatically.
    pub(crate) fn has_running_local_turn_in_thread(
        &self,
        chat_id: u64,
        thread_id: Option<&str>,
    ) -> bool {
        let key: LocalTurnKey = (
            chat_id,
            thread_id
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string),
        );
        let mut guard = self.bot_browser.active_local_turns.lock();
        match guard.get(&key) {
            Some((_, handle)) if !handle.is_finished() => true,
            Some(_) => {
                guard.remove(&key);
                false
            }
            None => false,
        }
    }

    /// Returns `true` if `chat_id` currently has any live, unfinished local Fabushi bot turn
    /// (in Main Chat or any Side Chat), pruning finished `JoinHandle` entries automatically.
    pub(crate) fn has_running_local_turn(&self, chat_id: u64) -> bool {
        let mut guard = self.bot_browser.active_local_turns.lock();
        let finished_keys: Vec<LocalTurnKey> = guard
            .iter()
            .filter(|((cid, _), (_, handle))| *cid == chat_id && handle.is_finished())
            .map(|(k, _)| k.clone())
            .collect();
        for key in finished_keys {
            guard.remove(&key);
        }
        guard.keys().any(|(cid, _)| *cid == chat_id)
    }

    /// Cancels or resumes any paused browser automation sessions owned by `chat_id` so a
    /// stop/follow-up turn never stays wedged behind a stale `BrowserControlGate` wait.
    pub(crate) fn unblock_paused_browser_sessions_for_chat(
        &mut self,
        chat_id: u64,
        cancel: bool,
    ) {
        let mut sids: Vec<String> = Vec::new();
        if let Some(sid) = self
            .bot_browser
            .browser_registry
            .active_session_id_for_chat(Some(chat_id as i64))
        {
            sids.push(sid);
        }
        for sid in self.bot_browser.browser_registry.list_session_ids() {
            let owned = self
                .bot_browser
                .browser_registry
                .tab_owner_chat_id(&sid)
                .is_some_and(|c| c > 0 && c as u64 == chat_id)
                || Self::extract_chat_id_from_browser_session_id(&sid) == Some(chat_id)
                || self.bot_fusion.browser_tab_owner_chat(&sid) == Some(chat_id);
            if owned && !sids.contains(&sid) {
                sids.push(sid);
            }
        }
        for sid in sids {
            self.bot_browser.active_takeover_reasons.remove(&sid);
            if let Some(sess) = self.bot_browser.browser_registry.get_session(&sid) {
                if cancel {
                    sess.user_cancel_ai();
                } else if matches!(
                    sess.control_mode(),
                    bot_browser::BrowserControlMode::WaitingForTakeover { .. }
                        | bot_browser::BrowserControlMode::UserTakeover { .. }
                ) {
                    let _ = sess.user_resume_ai_checked();
                }
            }
        }
    }

    /// Cancels an active 1:1 local Fabushi bot turn for a specific `(chat_id, thread_id)` pair.
    pub fn stop_active_local_turn_in_thread(
        &mut self,
        chat_id: u64,
        thread_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_zh = self.active_lang_id().starts_with("zh");
        let stopped_summary = if is_zh { "已手动停止" } else { "Stopped by user" };
        let normalized_tid = thread_id
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        let is_main_thread = normalized_tid.is_none();
        let mut topics_to_finalize: Vec<(String, String)> = Vec::new();
        if is_main_thread {
            if let Some(dropped_wakeups) = self.bot_browser.pending_watch_wakeups.remove(&chat_id) {
                for w in dropped_wakeups {
                    if let Some((bid, tid, _)) =
                        self.bot_browser.watch_activity_topics.remove(&w.watch_id)
                    {
                        topics_to_finalize.push((bid, tid));
                    }
                }
            }
        }
        let key: LocalTurnKey = (chat_id, normalized_tid);
        self.bot_browser.pending_takeover_resumes.remove(&key);
        self.bot_browser.local_turn_seq = self.bot_browser.local_turn_seq.wrapping_add(1);
        let cancel_seq = self.bot_browser.local_turn_seq;
        self.bot_browser
            .latest_turn_seq_by_chat
            .lock()
            .insert(key.clone(), cancel_seq);
        if let Some((_, bid, tid)) = self.bot_browser.active_local_turn_topics.lock().remove(&key) {
            topics_to_finalize.push((bid, tid));
        }
        let session_id_opt = self
            .bot_browser
            .active_local_turn_sessions
            .lock()
            .remove(&key)
            .map(|(_, sid)| sid);
        if let Some(ref host) = self.bot_browser.local_fabushi {
            let sid_to_cancel = session_id_opt.unwrap_or_else(|| match &key.1 {
                Some(tid) => format!("local_chat_{chat_id}_thread_{tid}"),
                None => format!("local_chat_{chat_id}"),
            });
            for (_, engine) in host.all_engines() {
                let _ = engine.cancel_session(&sid_to_cancel);
            }
            if is_main_thread {
                let watch_rt = host.watch_runtime();
                let rt = self.client.runtime().clone();
                let cid_i64 = chat_id as i64;
                rt.spawn(async move {
                    let _ = watch_rt.cancel_watches_for_chat(cid_i64, true).await;
                });
                let now_ms = chrono::Utc::now().timestamp_millis();
                for task in &mut self.bot_browser.background_watch_tasks {
                    if task.chat_id == Some(cid_i64) && task.is_active() {
                        task.status = WatchTaskStatus::Cancelled;
                        task.finished_at_ms = Some(now_ms);
                    }
                }
                let watch_ids_for_chat: Vec<String> = self
                    .bot_browser
                    .watch_activity_topics
                    .iter()
                    .filter(|(_, (_, _, wchat))| *wchat == chat_id)
                    .map(|(wid, _)| wid.clone())
                    .collect();
                for wid in watch_ids_for_chat {
                    if let Some((bid, tid, _)) = self.bot_browser.watch_activity_topics.remove(&wid)
                    {
                        topics_to_finalize.push((bid, tid));
                    }
                }
            }
        }
        self.unblock_paused_browser_sessions_for_chat(chat_id, true);
        if is_main_thread {
            self.mirror_point_and_chat_turn_cancelled(chat_id);
        }
        let stopped_turn =
            if let Some((_, handle)) = self.bot_browser.active_local_turns.lock().remove(&key) {
                handle.abort();
                true
            } else {
                false
            };
        for (bid, tid) in topics_to_finalize {
            self.finalize_activity_topic_if_orphaned(
                &bid,
                &tid,
                BotActivityStatus::Completed,
                Some(stopped_summary),
                cx,
            );
        }
        stopped_turn
    }

    /// Cancels the active 1:1 local Fabushi bot turn for `chat_id`'s currently viewed thread
    /// (Main Chat or active Side Chat).
    pub fn stop_active_local_turn(&mut self, chat_id: u64, cx: &mut Context<Self>) -> bool {
        let active_tid = {
            let st = self.stage.read(cx);
            if st.active_chat_id == Some(chat_id) && !st.draft_side_chat {
                st.active_thread_id.clone()
            } else {
                None
            }
        };
        self.stop_active_local_turn_in_thread(chat_id, active_tid.as_deref(), cx)
    }

    /// Cancels all active 1:1 local Fabushi bot turns (Main Chat + every Side Chat) for `chat_id`.
    pub fn stop_all_local_turns_for_chat(&mut self, chat_id: u64) {
        let mut topics_to_finalize: Vec<(String, String)> = Vec::new();
        if let Some(dropped_wakeups) = self.bot_browser.pending_watch_wakeups.remove(&chat_id) {
            for w in dropped_wakeups {
                if let Some((bid, tid, _)) =
                    self.bot_browser.watch_activity_topics.remove(&w.watch_id)
                {
                    topics_to_finalize.push((bid, tid));
                }
            }
        }
        self.bot_browser
            .pending_takeover_resumes
            .retain(|(cid, _), _| *cid != chat_id);
        let keys: Vec<LocalTurnKey> = {
            let mut active = self.bot_browser.active_local_turns.lock();
            let ks: Vec<LocalTurnKey> = active
                .keys()
                .filter(|(cid, _)| *cid == chat_id)
                .cloned()
                .collect();
            for k in &ks {
                if let Some((_, handle)) = active.remove(k) {
                    handle.abort();
                }
            }
            ks
        };
        {
            let mut turn_topics = self.bot_browser.active_local_turn_topics.lock();
            let tkeys: Vec<LocalTurnKey> = turn_topics
                .keys()
                .filter(|(cid, _)| *cid == chat_id)
                .cloned()
                .collect();
            for k in tkeys {
                if let Some((_, bid, tid)) = turn_topics.remove(&k) {
                    topics_to_finalize.push((bid, tid));
                }
            }
        }
        let cancelled_sids: Vec<String> = {
            let mut sessions = self.bot_browser.active_local_turn_sessions.lock();
            let skeys: Vec<LocalTurnKey> = sessions
                .keys()
                .filter(|(cid, _)| *cid == chat_id)
                .cloned()
                .collect();
            skeys
                .into_iter()
                .filter_map(|k| sessions.remove(&k).map(|(_, sid)| sid))
                .collect()
        };
        if let Some(ref host) = self.bot_browser.local_fabushi {
            let engines = host.all_engines();
            if cancelled_sids.is_empty() {
                let fallback = format!("local_chat_{chat_id}");
                for (_, engine) in &engines {
                    let _ = engine.cancel_session(&fallback);
                }
            } else {
                for sid in cancelled_sids {
                    for (_, engine) in &engines {
                        let _ = engine.cancel_session(&sid);
                    }
                }
            }
            let watch_rt = host.watch_runtime();
            let rt = self.client.runtime().clone();
            let cid_i64 = chat_id as i64;
            rt.spawn(async move {
                let _ = watch_rt.cancel_watches_for_chat(cid_i64, true).await;
            });
            let now_ms = chrono::Utc::now().timestamp_millis();
            for task in &mut self.bot_browser.background_watch_tasks {
                if task.chat_id == Some(cid_i64) && task.is_active() {
                    task.status = WatchTaskStatus::Cancelled;
                    task.finished_at_ms = Some(now_ms);
                }
            }
        }
        let watch_ids_for_chat: Vec<String> = self
            .bot_browser
            .watch_activity_topics
            .iter()
            .filter(|(_, (_, _, wchat))| *wchat == chat_id)
            .map(|(wid, _)| wid.clone())
            .collect();
        for wid in watch_ids_for_chat {
            if let Some((bid, tid, _)) = self.bot_browser.watch_activity_topics.remove(&wid) {
                topics_to_finalize.push((bid, tid));
            }
        }
        self.unblock_paused_browser_sessions_for_chat(chat_id, true);
        let mut seqs = self.bot_browser.latest_turn_seq_by_chat.lock();
        for k in keys {
            self.bot_browser.local_turn_seq = self.bot_browser.local_turn_seq.wrapping_add(1);
            seqs.insert(k, self.bot_browser.local_turn_seq);
        }
        self.bot_browser.local_turn_seq = self.bot_browser.local_turn_seq.wrapping_add(1);
        seqs.insert((chat_id, None), self.bot_browser.local_turn_seq);
        drop(seqs);

        if !topics_to_finalize.is_empty() {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let store = self.ensure_fabushi_harness().activity_store();
            for (bid, tid) in topics_to_finalize {
                let _ = store.finalize_topic_if_active(
                    &bid,
                    &tid,
                    BotActivityStatus::Completed,
                    None,
                    now_ms,
                );
            }
        }
    }

    /// Immediately wakes a sleeping background watch task on user request (`Wake Now`).
    pub fn wake_background_watch_task(&mut self, watch_id: String, cx: &mut Context<Self>) {
        let Some(host) = self.bot_browser.local_fabushi.clone() else {
            return;
        };
        match host.watch_runtime().wake_now(&watch_id) {
            Ok(true) => {
                let lang = self.active_lang_id();
                self.show_toast(
                    tr_str(lang, "已触发立即唤醒助手", "Waking assistant now"),
                    1800,
                    cx,
                );
            }
            Ok(false) => {}
            Err(err) => {
                self.show_toast(err, 2200, cx);
            }
        }
    }

    /// Cancels a background watch task (optionally killing its underlying background terminal process).
    pub fn cancel_background_watch_task(
        &mut self,
        watch_id: String,
        kill_process: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.bot_browser.local_fabushi.clone() else {
            return;
        };
        let is_zh = self.active_lang_id().starts_with("zh");
        let rt = self.client.runtime().clone();
        let watch_rt = host.watch_runtime();
        let wid = watch_id.clone();
        rt.spawn(async move {
            let _ = watch_rt.cancel_watch(&wid, kill_process).await;
        });
        let mut cancelled_chat: Option<u64> = None;
        if let Some(task) = self
            .bot_browser
            .background_watch_tasks
            .iter_mut()
            .find(|t| t.watch_id == watch_id)
        {
            task.status = WatchTaskStatus::Cancelled;
            task.finished_at_ms = Some(chrono::Utc::now().timestamp_millis());
            cancelled_chat = task.chat_id.filter(|&c| c > 0).map(|c| c as u64);
        }
        if let Some((bid, tid, wchat)) = self.bot_browser.watch_activity_topics.remove(&watch_id) {
            self.finalize_activity_topic_if_orphaned(
                &bid,
                &tid,
                BotActivityStatus::Completed,
                Some(if is_zh {
                    "已取消后台监听"
                } else {
                    "Background watch cancelled"
                }),
                cx,
            );
            self.clear_sleeping_chat_indicators_if_idle(wchat, cx);
        } else if let Some(cid) = cancelled_chat {
            self.clear_sleeping_chat_indicators_if_idle(cid, cx);
        }
        cx.notify();
    }

    /// Jumps directly from a clicked background task (in the bottom popover or switcher) to its
    /// dedicated content tab in the right split panel:
    /// - `Browser` watch task -> opens `SidePanelPaneKind::Browser` and focuses that exact browser tab.
    /// - `Terminal` / `File` / `Http` / `Timer` / `Composite` -> opens `SidePanelPaneKind::Tasks`
    ///   focused on `watch_id`'s live numbered output viewer.
    pub fn open_background_watch_task(&mut self, watch_id: String, cx: &mut Context<Self>) {
        self.bot_browser.tasks_popover_open = false;
        let task_opt = self
            .bot_browser
            .background_watch_tasks
            .iter()
            .find(|t| t.watch_id == watch_id)
            .cloned();
        let Some(task) = task_opt else {
            return;
        };
        if task.kind == WatchTaskKind::Browser {
            let active_cid = self.ensure_active_side_panel_chat_bound(cx);
            let bw = self.ensure_browser_workspace_background(cx);
            let sid = task.browser_session_id.clone();
            let url = task.browser_url.clone();
            bw.update(cx, |w, wcx| {
                let _ = w.activate_tab_for_watch(sid.as_deref(), url.as_deref(), wcx);
            });
            let resolved_tid = sid.or_else(|| bw.read(cx).session.active_tab_id.clone());
            if let Some(tid) = resolved_tid {
                if !self.floating_tabs.detached_browser_tab_ids().contains(&tid) {
                    self.register_browser_tab_for_chat(active_cid, tid, true, true, cx);
                }
            }
            self.bot_fusion.side_panel.browser_page_tabs_shown = true;
            self.open_unified_side_panel_pane(
                crate::views::openbot::side_panel::SidePanelPaneKind::Browser,
                cx,
            );
            self.sync_side_browser_pane_from_workspace(cx);
        } else {
            self.bot_browser.selected_background_task_id = Some(task.watch_id);
            self.open_unified_side_panel_pane(
                crate::views::openbot::side_panel::SidePanelPaneKind::Tasks,
                cx,
            );
        }
        cx.notify();
    }

    /// Propagates the current `local_fabushi` pointer unconditionally (`!Arc::ptr_eq`)
    /// into an already-open `BrowserWorkspace`.
    pub fn sync_local_fabushi_to_browser_workspace(&mut self, cx: &mut Context<Self>) {
        let Some(ref host) = self.bot_browser.local_fabushi else {
            return;
        };
        let Some(bw) = self.browser_workspace.clone() else {
            return;
        };
        let host_clone = Arc::clone(host);
        bw.update(cx, |w, wcx| {
            let needs_update = w
                .local_fabushi
                .as_ref()
                .is_none_or(|cur| !Arc::ptr_eq(cur, &host_clone));
            if needs_update {
                w.set_local_fabushi(host_clone);
                wcx.notify();
            }
        });
    }

    /// Lazily initializes a local `CredentialVault` + `BotBrowserOrchestrator` rooted at `preferences_dir/bot_browser`.
    pub fn ensure_bot_browser_orchestrator(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<Arc<BotBrowserOrchestrator>, BotBrowserError> {
        if let Some(ref existing) = self.bot_browser.orchestrator {
            return Ok(Arc::clone(existing));
        }
        let harness = self.ensure_fabushi_harness();
        let data_dir = harness.bot_browser_dir(self.session_sync.user_id);
        harness.record_runtime_component("bot_browser", &data_dir);
        let scope_slug = self.active_account_scope_slug();
        let vault = if let Some(ref key) = self.bot_browser.unlocked_vault_key {
            CredentialVault::open(data_dir.join("vault.db"), key.as_ref())?
        } else {
            open_default_local_vault(
                &data_dir.join("vault.db"),
                &data_dir.join("vault.key"),
                scope_slug.as_deref(),
            )?
        };
        let shared_cef_host = self.ensure_cef_host();
        let orch = Arc::new(BotBrowserOrchestrator::with_cef_host(
            OrchestratorConfig::new(data_dir),
            Arc::new(vault),
            shared_cef_host,
        ));
        if let Some((mgr, bridges, pool)) = self.ensure_fingerprint_runtime(cx) {
            orch.attach_fingerprint_runtime(mgr, bridges, pool);
        }
        self.attach_bot_browser_orchestrator(Arc::clone(&orch), cx);
        Ok(orch)
    }

    /// Returns `true` when `local_fabushi` is attached and has a usable non-placeholder AI provider configured locally.
    pub fn can_run_local_fabushi_turn(&self, _cx: &App) -> bool {
        let uid_str = self.session_sync.user_id.map(|u| u.to_string());
        self.bot_browser.local_fabushi.as_ref().is_some_and(|host| {
            has_usable_local_fabushi_provider_for_user(host, uid_str.as_deref())
                || has_usable_local_fabushi_provider_for_user(host, None)
        })
    }

    /// Returns `true` when the desktop session is still completing startup local `FabushiBotHost`
    /// attachment or local AI subscription discovery/hydration, so Local-First bots MUST wait for
    /// local readiness instead of silently falling back to cloud execution.
    pub fn is_local_fabushi_bootstrap_pending(&self, cx: &App) -> bool {
        self.is_authenticated
            && self.session_sync.user_id.is_some()
            && !self.can_run_local_fabushi_turn(cx)
            && (self.bot_browser.local_bootstrap_in_progress
                || self.bot_browser.local_subscriptions_bootstrap_in_progress)
    }

    /// Single authoritative desktop check deciding whether outgoing messages/forwards/media/cards
    /// in `chat_id` MUST set `skip_server_bot_reply = true` so `gpui_telegram_server` never fires
    /// a shadow cloud turn for a Local-First bot (including while local bootstrap is finishing)
    /// or a locally orchestrated group chat.
    pub fn should_skip_server_bot_reply(&self, chat_id: u64, cx: &App) -> bool {
        if let Some(_target) = self.resolve_fabushi_bot_target(chat_id, cx) {
            if self.can_run_local_fabushi_turn(cx) || self.is_local_fabushi_bootstrap_pending(cx) {
                return true;
            }
        }
        self.is_group_chat_by_id(chat_id, cx)
            && self.should_run_local_group_orchestration(chat_id, cx)
    }

    /// Runs a local Fabushi bot turn immediately when local providers are ready, or briefly awaits
    /// in-flight startup local bootstrap (`<= 6s`) before running locally so a Local-First bot
    /// NEVER silently falls back to cloud behind a green `• 本机` badge.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_local_fabushi_turn_or_wait_bootstrap_in_thread(
        &mut self,
        chat_id: u64,
        target_thread_id: Option<String>,
        target: LocalFabushiBotTarget,
        explicit_session_id: Option<String>,
        prompt: String,
        images: Vec<fabushi_agent::hermes::HermesImageAttachment>,
        attachments: Vec<LocalTurnAttachment>,
        cx: &mut Context<Self>,
    ) {
        if self.can_run_local_fabushi_turn(cx) {
            self.spawn_local_fabushi_turn_with_attachments_in_thread(
                chat_id,
                target_thread_id,
                target,
                explicit_session_id,
                prompt,
                images,
                attachments,
                cx,
            );
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let lang = self.active_lang_id().to_string();
        let is_zh = lang.starts_with("zh");
        let init_label = tr_str(
            &lang,
            "本机引擎初始化中…",
            "Initializing local engine…",
        )
        .to_string();
        let is_side_chat = target_thread_id.is_some();
        if !is_side_chat {
            self.sidebar.update(cx, |sb, sb_cx| {
                sb.set_typing(chat_id, Some(init_label.clone()));
                sb.set_bot_execution_state(chat_id, "working");
                sb_cx.notify();
            });
        }
        self.stage.update(cx, |st, st_cx| {
            if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                st.is_bot_chat = true;
                st.set_bot_activity("thinking", Some(init_label.clone()));
                st.start_bot_activity_ticker(st_cx);
                st_cx.notify();
            }
        });
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let deadline = std::time::Instant::now() + Duration::from_secs(6);
            let mut ready = false;
            loop {
                app.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let check = weak
                    .update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return Some(false);
                        }
                        if !shell.magpie_local.discovered_items.is_empty() {
                            shell.sync_discovered_subscriptions_to_local_fabushi_and_vault(cx);
                        }
                        if shell.can_run_local_fabushi_turn(cx) {
                            Some(true)
                        } else if !shell.is_local_fabushi_bootstrap_pending(cx) {
                            Some(false)
                        } else {
                            None
                        }
                    })
                    .ok()
                    .flatten();
                match check {
                    Some(true) => {
                        ready = true;
                        break;
                    }
                    Some(false) => break,
                    None => {
                        if std::time::Instant::now() >= deadline {
                            break;
                        }
                    }
                }
            }
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if ready || shell.can_run_local_fabushi_turn(cx) {
                    shell.spawn_local_fabushi_turn_with_attachments_in_thread(
                        chat_id,
                        target_thread_id,
                        target,
                        explicit_session_id,
                        prompt,
                        images,
                        attachments,
                        cx,
                    );
                } else {
                    shell.sync_active_bot_execution_hud_to_stage(cx);
                    let msg = if is_zh {
                        "本机暂无可用 AI 模型（未静默切换至云端）。请在「AI 供应商设置」连接本机模型，或在顶部状态栏将该 Bot 切换为「云端托管」。"
                    } else {
                        "No usable local AI provider is ready (blocked silent cloud fallback). Connect a local provider in AI Provider Settings or switch this bot to Cloud in the top bar."
                    };
                    shell.apply_local_fabushi_turn_error_to_shell_in_thread(
                        chat_id,
                        target_thread_id.as_deref(),
                        target.bot_user_id,
                        &target.display_name,
                        msg,
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Point-and-Chat-aware variant of [`Self::spawn_local_fabushi_turn_or_wait_bootstrap_in_thread`]
    /// that forwards trust-boundary-fenced `extra_structured_context_sections`, binds the live
    /// streaming mirror `(chat_id, turn_seq, assistant_turn_item_id)`, and surfaces honest provider
    /// errors straight into `PointAndChatSharedState`.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_local_fabushi_turn_or_wait_bootstrap_for_point_and_chat(
        &mut self,
        chat_id: u64,
        target: LocalFabushiBotTarget,
        prompt: String,
        images: Vec<fabushi_agent::hermes::HermesImageAttachment>,
        extra_structured_context_sections: Vec<String>,
        assistant_turn_item_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.can_run_local_fabushi_turn(cx) {
            if let Some(turn_seq) = self.spawn_local_fabushi_turn_with_structured_context(
                chat_id,
                None,
                target,
                None,
                prompt,
                images,
                Vec::new(),
                extra_structured_context_sections,
                cx,
            ) {
                self.point_and_chat.active_turn_mirror =
                    Some((chat_id, turn_seq, assistant_turn_item_id));
                self.point_and_chat.pending_bootstrap_turn = None;
            }
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            self.mirror_point_and_chat_turn_error(
                chat_id,
                None,
                tr_str(
                    self.active_lang_id(),
                    "请先登录 Fabushi 账号后再使用指向提问。",
                    "Sign in to Fabushi before sending a Point and Chat prompt.",
                ),
                false,
            );
            return;
        };
        self.point_and_chat.pending_bootstrap_turn =
            Some((chat_id, assistant_turn_item_id.clone()));
        let lang = self.active_lang_id().to_string();
        let is_zh = lang.starts_with("zh");
        let init_label = tr_str(
            &lang,
            "本机引擎初始化中…",
            "Initializing local engine…",
        )
        .to_string();
        self.mirror_point_and_chat_progress_unsequenced(chat_id, Some(init_label));
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let deadline = std::time::Instant::now() + Duration::from_secs(6);
            let mut ready = false;
            loop {
                app.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let check = weak
                    .update(app, |shell, cx| {
                        if !fence.is_valid(shell)
                            || shell.point_and_chat.pending_bootstrap_turn.as_ref()
                                != Some(&(chat_id, assistant_turn_item_id.clone()))
                        {
                            return Some(false);
                        }
                        if !shell.magpie_local.discovered_items.is_empty() {
                            shell.sync_discovered_subscriptions_to_local_fabushi_and_vault(cx);
                        }
                        if shell.can_run_local_fabushi_turn(cx) {
                            Some(true)
                        } else if !shell.is_local_fabushi_bootstrap_pending(cx) {
                            Some(false)
                        } else {
                            None
                        }
                    })
                    .ok()
                    .flatten();
                match check {
                    Some(true) => {
                        ready = true;
                        break;
                    }
                    Some(false) => break,
                    None => {
                        if std::time::Instant::now() >= deadline {
                            break;
                        }
                    }
                }
            }
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.point_and_chat.pending_bootstrap_turn.as_ref()
                        != Some(&(chat_id, assistant_turn_item_id.clone()))
                {
                    return;
                }
                shell.point_and_chat.pending_bootstrap_turn = None;
                if ready || shell.can_run_local_fabushi_turn(cx) {
                    if let Some(turn_seq) = shell.spawn_local_fabushi_turn_with_structured_context(
                        chat_id,
                        None,
                        target,
                        None,
                        prompt,
                        images,
                        Vec::new(),
                        extra_structured_context_sections,
                        cx,
                    ) {
                        shell.point_and_chat.active_turn_mirror =
                            Some((chat_id, turn_seq, assistant_turn_item_id));
                    }
                } else {
                    let msg = if is_zh {
                        "本机暂无可用 AI 模型。请打开「AI 供应商设置」连接支持视觉理解的模型后重试。"
                    } else {
                        "No local AI provider is ready. Open Provider Settings to connect a vision-capable model and retry."
                    };
                    shell.mirror_point_and_chat_turn_error(chat_id, None, msg, true);
                    shell.apply_local_fabushi_turn_error_to_shell_in_thread(
                        chat_id,
                        None,
                        target.bot_user_id,
                        &target.display_name,
                        msg,
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Resolves whether `chat_id` is an eligible Local-First Fabushi Bot DM (including owned bots,
    /// `@fabushi_ai_bot`, and non-owned public companion Fabushi bots such as `@fabushi_bot`, while
    /// excluding `@BotFather`, `@CreatorStudioBot`, coding agent bots, standard external bots,
    /// groups/channels, and any bot the user explicitly pinned to `BotExecutionMode::CloudOnly`).
    pub fn resolve_fabushi_bot_target(
        &self,
        chat_id: u64,
        cx: &App,
    ) -> Option<LocalFabushiBotTarget> {
        let rich_chat = self.session_sync.rich_chats_by_id.get(&chat_id);
        if rich_chat
            .is_some_and(|rc| rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3 | 5))
        {
            return None;
        }
        let sb = self.sidebar.read(cx);
        if sb
            .dialogs
            .iter()
            .any(|d| d.id == chat_id && (d.folder == "Groups" || d.folder == "Channels"))
        {
            return None;
        }

        let peer_uid = self
            .session_sync
            .chat_peer_user_ids
            .get(&chat_id)
            .copied()
            .or_else(|| rich_chat.and_then(|rc| rc.peer_user_id))
            .or_else(|| {
                ((700_000_000..750_000_000).contains(&chat_id))
                    .then_some(OFFICIAL_DEFAULT_BOT_USER_ID as u64)
            });

        if matches!(
            peer_uid,
            Some(uid) if uid == BOTFATHER_USER_ID as u64 || uid == CREATOR_STUDIO_BOT_USER_ID as u64
        ) {
            return None;
        }

        let peer_uname = rich_chat
            .and_then(|rc| rc.peer_username.as_deref().or(rc.username.as_deref()))
            .map(|u| u.trim().trim_start_matches('@').to_ascii_lowercase());
        if peer_uname
            .as_deref()
            .is_some_and(|u| u == "botfather" || u == "creatorstudiobot")
        {
            return None;
        }

        if let Some(fb) = self.miniapps.fabushi_bots.iter().find(|fb| {
            peer_uid == Some(fb.bot_user_id.max(0) as u64)
                || fb.companion_chat_id == Some(chat_id as i64)
                || peer_uname
                    .as_deref()
                    .is_some_and(|u| !u.is_empty() && fb.username.eq_ignore_ascii_case(u))
        }) {
            let bot_u64 = fb.bot_user_id.max(0) as u64;
            let pref = self.preferences.bot_execution_mode(bot_u64);
            if classify_fabushi_bot_local_eligibility(
                fb.bot_user_id,
                true,
                fb.coding_agent.is_some(),
                pref,
            )
            .is_err()
            {
                return None;
            }
            return Some(LocalFabushiBotTarget {
                bot_user_id: fb.bot_user_id,
                display_name: if fb.display_name.trim().is_empty() {
                    fb.username.clone()
                } else {
                    fb.display_name.clone()
                },
                provision_spec: Some(FabushiBotProvisionSpec {
                    bot_user_id: fb.bot_user_id,
                    owner_user_id: fb.owner_user_id,
                    username: fb.username.clone(),
                    display_name: fb.display_name.clone(),
                    description: fb.description.clone(),
                    title: fb.title.clone(),
                    agent_id: (!fb.agent_id.trim().is_empty()).then(|| fb.agent_id.clone()),
                    avatar_shape: (!fb.avatar_shape.trim().is_empty())
                        .then(|| fb.avatar_shape.clone()),
                    avatar_color: (!fb.avatar_color.trim().is_empty())
                        .then(|| fb.avatar_color.clone()),
                    preferred_model: {
                        let comp_prof = self.computers.bot_profiles.get(&bot_u64);
                        let raw = match comp_prof {
                            Some(p) if !p.preferred_model.trim().is_empty() => {
                                p.preferred_model.trim()
                            }
                            Some(p) if p.updated_at_ms > 0 => "",
                            _ => fb.preferred_model.trim(),
                        };
                        (!raw.is_empty()
                            && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(
                                raw,
                            ))
                        .then(|| raw.to_string())
                    },
                    thinking_level: (!fb.thinking_level.trim().is_empty())
                        .then(|| fb.thinking_level.clone()),
                    approval_mode: (!fb.approval_mode.trim().is_empty())
                        .then(|| fb.approval_mode.clone()),
                    toolset_preset: (!fb.toolset_preset.trim().is_empty())
                        .then(|| fb.toolset_preset.clone()),
                    commands: Vec::new(),
                    inline_mode_enabled: false,
                }),
            });
        }

        if let Some(prof) = self.miniapps.bot_profiles_cache.values().find(|p| {
            peer_uid == Some(p.bot.bot_user_id.max(0) as u64)
                || peer_uname
                    .as_deref()
                    .is_some_and(|u| !u.is_empty() && p.bot.username.eq_ignore_ascii_case(u))
        }) {
            let bot_u64 = prof.bot.bot_user_id.max(0) as u64;
            let pref = self.preferences.bot_execution_mode(bot_u64);
            if classify_fabushi_bot_local_eligibility(
                prof.bot.bot_user_id,
                prof.bot.is_fabushi_bot,
                prof.bot.coding_agent.is_some(),
                pref,
            )
            .is_err()
            {
                return None;
            }
            let effective_desc = if !prof.bot.ai_persona.trim().is_empty() {
                prof.bot.ai_persona.clone()
            } else if !prof.bot.description.trim().is_empty() {
                prof.bot.description.clone()
            } else {
                prof.bot.about.clone()
            };
            return Some(LocalFabushiBotTarget {
                bot_user_id: prof.bot.bot_user_id,
                display_name: if prof.bot.display_name.trim().is_empty() {
                    prof.bot.username.clone()
                } else {
                    prof.bot.display_name.clone()
                },
                provision_spec: Some(FabushiBotProvisionSpec {
                    bot_user_id: prof.bot.bot_user_id,
                    owner_user_id: prof.bot.owner_user_id,
                    username: prof.bot.username.clone(),
                    display_name: prof.bot.display_name.clone(),
                    description: effective_desc,
                    title: prof.bot.about.clone(),
                    agent_id: (!prof.bot.agent_id.trim().is_empty())
                        .then(|| prof.bot.agent_id.clone()),
                    avatar_shape: (!prof.bot.avatar_shape.trim().is_empty())
                        .then(|| prof.bot.avatar_shape.clone()),
                    avatar_color: (!prof.bot.avatar_color.trim().is_empty())
                        .then(|| prof.bot.avatar_color.clone()),
                    preferred_model: {
                        let comp_prof = self.computers.bot_profiles.get(&bot_u64);
                        let raw = match comp_prof {
                            Some(p) if !p.preferred_model.trim().is_empty() => {
                                p.preferred_model.trim()
                            }
                            Some(p) if p.updated_at_ms > 0 => "",
                            _ => prof.bot.preferred_model.trim(),
                        };
                        (!raw.is_empty()
                            && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(
                                raw,
                            ))
                        .then(|| raw.to_string())
                    },
                    thinking_level: (!prof.bot.thinking_level.trim().is_empty())
                        .then(|| prof.bot.thinking_level.clone()),
                    approval_mode: (!prof.bot.approval_mode.trim().is_empty())
                        .then(|| prof.bot.approval_mode.clone()),
                    toolset_preset: (!prof.bot.toolset_preset.trim().is_empty())
                        .then(|| prof.bot.toolset_preset.clone()),
                    commands: prof.bot.commands.clone(),
                    inline_mode_enabled: prof.bot.is_inline,
                }),
            });
        }

        if let Some(b) = self
            .miniapps
            .my_bots
            .iter()
            .chain(self.miniapps.attach_menu_bots.iter())
            .find(|b| {
                peer_uid == Some(b.bot_user_id.max(0) as u64)
                    || peer_uname
                        .as_deref()
                        .is_some_and(|u| !u.is_empty() && b.username.eq_ignore_ascii_case(u))
            })
        {
            let bot_u64 = b.bot_user_id.max(0) as u64;
            let pref = self.preferences.bot_execution_mode(bot_u64);
            if classify_fabushi_bot_local_eligibility(
                b.bot_user_id,
                b.is_fabushi_bot,
                b.coding_agent.is_some(),
                pref,
            )
            .is_err()
            {
                return None;
            }
            let effective_desc = if !b.ai_persona.trim().is_empty() {
                b.ai_persona.clone()
            } else if !b.description.trim().is_empty() {
                b.description.clone()
            } else {
                b.about.clone()
            };
            return Some(LocalFabushiBotTarget {
                bot_user_id: b.bot_user_id,
                display_name: if b.display_name.trim().is_empty() {
                    b.username.clone()
                } else {
                    b.display_name.clone()
                },
                provision_spec: Some(FabushiBotProvisionSpec {
                    bot_user_id: b.bot_user_id,
                    owner_user_id: b.owner_user_id,
                    username: b.username.clone(),
                    display_name: b.display_name.clone(),
                    description: effective_desc,
                    title: b.about.clone(),
                    agent_id: (!b.agent_id.trim().is_empty()).then(|| b.agent_id.clone()),
                    avatar_shape: (!b.avatar_shape.trim().is_empty())
                        .then(|| b.avatar_shape.clone()),
                    avatar_color: (!b.avatar_color.trim().is_empty())
                        .then(|| b.avatar_color.clone()),
                    preferred_model: {
                        let comp_prof = self.computers.bot_profiles.get(&bot_u64);
                        let raw = match comp_prof {
                            Some(p) if !p.preferred_model.trim().is_empty() => {
                                p.preferred_model.trim()
                            }
                            Some(p) if p.updated_at_ms > 0 => "",
                            _ => b.preferred_model.trim(),
                        };
                        (!raw.is_empty()
                            && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(
                                raw,
                            ))
                        .then(|| raw.to_string())
                    },
                    thinking_level: (!b.thinking_level.trim().is_empty())
                        .then(|| b.thinking_level.clone()),
                    approval_mode: (!b.approval_mode.trim().is_empty())
                        .then(|| b.approval_mode.clone()),
                    toolset_preset: (!b.toolset_preset.trim().is_empty())
                        .then(|| b.toolset_preset.clone()),
                    commands: b.commands.clone(),
                    inline_mode_enabled: b.is_inline,
                }),
            });
        }

        // Flagship companion `@fabushi_bot` fallback when catalog/install metadata arrived before
        // `fabushi_bots` finished hydrating.
        let flagship_bot_id = self.resolve_flagship_companion_bot_id();
        if let Some(comp_id) = flagship_bot_id {
            let is_flagship_chat = peer_uid == Some(comp_id)
                || peer_uname.as_deref() == Some("fabushi_bot");
            if is_flagship_chat {
                let pref = self.preferences.bot_execution_mode(comp_id);
                if classify_fabushi_bot_local_eligibility(comp_id as i64, true, false, pref).is_ok()
                {
                    let safe_title = sb
                        .dialogs
                        .iter()
                        .find(|d| d.id == chat_id)
                        .map(|d| d.peer_name.clone())
                        .filter(|t| !t.trim().is_empty())
                        .unwrap_or_else(|| "全球法布施".to_string());
                    return Some(LocalFabushiBotTarget {
                        bot_user_id: comp_id as i64,
                        display_name: safe_title.clone(),
                        provision_spec: Some(FabushiBotProvisionSpec {
                            bot_user_id: comp_id as i64,
                            owner_user_id: 0,
                            username: "fabushi_bot".to_string(),
                            display_name: safe_title,
                            description: String::new(),
                            title: "Fabushi Companion Agent".to_string(),
                            agent_id: Some("fabushi-bot".to_string()),
                            avatar_shape: None,
                            avatar_color: None,
                            preferred_model: None,
                            thinking_level: None,
                            approval_mode: None,
                            toolset_preset: None,
                            commands: Vec::new(),
                            inline_mode_enabled: false,
                        }),
                    });
                }
                return None;
            }
        }

        if peer_uid == Some(OFFICIAL_DEFAULT_BOT_USER_ID as u64) {
            let pref = self
                .preferences
                .bot_execution_mode(OFFICIAL_DEFAULT_BOT_USER_ID as u64);
            if classify_fabushi_bot_local_eligibility(
                OFFICIAL_DEFAULT_BOT_USER_ID,
                true,
                false,
                pref,
            )
            .is_err()
            {
                return None;
            }
            let safe_title = sb
                .dialogs
                .iter()
                .find(|d| d.id == chat_id)
                .map(|d| d.peer_name.clone())
                .or_else(|| {
                    let st = self.stage.read(cx);
                    (st.active_chat_id == Some(chat_id)).then(|| st.chat_title.clone())
                })
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "Fabushi AI".to_string());
            return Some(LocalFabushiBotTarget {
                bot_user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
                display_name: safe_title,
                provision_spec: None,
            });
        }

        None
    }

    /// Resolves the live execution surface (`Local` vs `Cloud`), workspace path, credential
    /// summary, and per-bot preference for the chat top status bar (`SessionHud`).
    pub(crate) fn resolve_active_bot_execution_info(
        &self,
        chat_id: i64,
        cx: &Context<Self>,
    ) -> Option<ActiveBotExecutionInfo> {
        if chat_id <= 0 {
            return None;
        }
        let cid = chat_id as u64;
        let rich_chat = self.session_sync.rich_chats_by_id.get(&cid);
        if rich_chat
            .is_some_and(|rc| rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3 | 5))
        {
            return None;
        }
        let sb = self.sidebar.read(cx);
        if sb
            .dialogs
            .iter()
            .any(|d| d.id == cid && (d.folder == "Groups" || d.folder == "Channels"))
        {
            return None;
        }

        let peer_uid = self
            .session_sync
            .chat_peer_user_ids
            .get(&cid)
            .copied()
            .or_else(|| rich_chat.and_then(|rc| rc.peer_user_id))
            .or_else(|| {
                ((700_000_000..750_000_000).contains(&cid))
                    .then_some(OFFICIAL_DEFAULT_BOT_USER_ID as u64)
            });
        let peer_uname = rich_chat
            .and_then(|rc| rc.peer_username.as_deref().or(rc.username.as_deref()))
            .map(|u| u.trim().trim_start_matches('@').to_ascii_lowercase());

        let matched_fb = self.miniapps.fabushi_bots.iter().find(|fb| {
            peer_uid == Some(fb.bot_user_id.max(0) as u64)
                || fb.companion_chat_id == Some(chat_id)
                || peer_uname
                    .as_deref()
                    .is_some_and(|u| !u.is_empty() && fb.username.eq_ignore_ascii_case(u))
        });
        let matched_prof = self.miniapps.bot_profiles_cache.values().find(|p| {
            peer_uid == Some(p.bot.bot_user_id.max(0) as u64)
                || peer_uname
                    .as_deref()
                    .is_some_and(|u| !u.is_empty() && p.bot.username.eq_ignore_ascii_case(u))
        });
        let matched_reg = self
            .miniapps
            .my_bots
            .iter()
            .chain(self.miniapps.attach_menu_bots.iter())
            .find(|b| {
                peer_uid == Some(b.bot_user_id.max(0) as u64)
                    || peer_uname
                        .as_deref()
                        .is_some_and(|u| !u.is_empty() && b.username.eq_ignore_ascii_case(u))
            });
        let flagship_id = self.resolve_flagship_companion_bot_id();
        let is_bot_chat = matched_fb.is_some()
            || matched_prof.is_some()
            || matched_reg.is_some()
            || self.is_chat_bot(cid, cx)
            || peer_uid == Some(OFFICIAL_DEFAULT_BOT_USER_ID as u64)
            || peer_uid == Some(BOTFATHER_USER_ID as u64)
            || peer_uid == Some(CREATOR_STUDIO_BOT_USER_ID as u64)
            || (flagship_id.is_some() && peer_uid == flagship_id);
        if !is_bot_chat {
            return None;
        }

        let bot_user_id: u64 = matched_fb
            .map(|fb| fb.bot_user_id.max(0) as u64)
            .or_else(|| matched_prof.map(|p| p.bot.bot_user_id.max(0) as u64))
            .or_else(|| matched_reg.map(|b| b.bot_user_id.max(0) as u64))
            .or(peer_uid)
            .unwrap_or(OFFICIAL_DEFAULT_BOT_USER_ID as u64);

        let bot_display_name = matched_fb
            .map(|fb| {
                if fb.display_name.trim().is_empty() {
                    fb.username.clone()
                } else {
                    fb.display_name.clone()
                }
            })
            .or_else(|| {
                matched_prof.map(|p| {
                    if p.bot.display_name.trim().is_empty() {
                        p.bot.username.clone()
                    } else {
                        p.bot.display_name.clone()
                    }
                })
            })
            .or_else(|| {
                matched_reg.map(|b| {
                    if b.display_name.trim().is_empty() {
                        b.username.clone()
                    } else {
                        b.display_name.clone()
                    }
                })
            })
            .or_else(|| {
                sb.dialogs
                    .iter()
                    .find(|d| d.id == cid)
                    .map(|d| d.peer_name.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "Fabushi Bot".to_string());

        let is_coding_agent = matched_fb.is_some_and(|fb| fb.coding_agent.is_some())
            || matched_prof.is_some_and(|p| p.bot.coding_agent.is_some())
            || matched_reg.is_some_and(|b| b.coding_agent.is_some());
        let is_fabushi_bot = matched_fb.is_some()
            || matched_prof.is_some_and(|p| p.bot.is_fabushi_bot)
            || matched_reg.is_some_and(|b| b.is_fabushi_bot)
            || bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID as u64
            || (flagship_id == Some(bot_user_id));

        let preference = self.preferences.bot_execution_mode(bot_user_id);
        let eligibility = classify_fabushi_bot_local_eligibility(
            bot_user_id as i64,
            is_fabushi_bot,
            is_coding_agent,
            preference,
        );
        let locked_to_cloud = matches!(
            eligibility,
            Err("server_managed_botfather")
                | Err("server_managed_creator_studio")
                | Err("coding_agent_runtime")
                | Err("standard_external_bot")
        );

        let local_ready = self.can_run_local_fabushi_turn(cx);
        let local_bootstrapping = !local_ready && self.is_local_fabushi_bootstrap_pending(cx);
        let resolves_local = self.resolve_fabushi_bot_target(cid, cx).is_some();
        let (surface, reason) = match eligibility {
            Err("server_managed_botfather") => (
                ActiveBotExecutionSurface::Cloud,
                "官方 @BotFather 系统机器人，固定由云端运行".to_string(),
            ),
            Err("server_managed_creator_studio") => (
                ActiveBotExecutionSurface::Cloud,
                "官方 @CreatorStudioBot 创作服务，固定由云端运行".to_string(),
            ),
            Err("coding_agent_runtime") => (
                ActiveBotExecutionSurface::Cloud,
                "编程智能体使用独立 Coding Runtime 运行".to_string(),
            ),
            Err("standard_external_bot") => (
                ActiveBotExecutionSurface::Cloud,
                "外部标准 Webhook 机器人，固定由云端转发".to_string(),
            ),
            Err("user_selected_cloud_only") => (
                ActiveBotExecutionSurface::Cloud,
                "已为该 Bot 开启「仅云端托管」模式".to_string(),
            ),
            Ok(()) if local_ready && resolves_local => (
                ActiveBotExecutionSurface::Local,
                "本机进程内优先执行（直连本地文件、浏览器、桌面应用与 MiniApp WebMCP）"
                    .to_string(),
            ),
            Ok(()) if local_bootstrapping && resolves_local => (
                ActiveBotExecutionSurface::Cloud,
                LOCAL_BOOTSTRAP_PENDING_REASON_ZH.to_string(),
            ),
            Ok(()) => (
                ActiveBotExecutionSurface::Cloud,
                "本机尚未配置可用本地 AI 供应商，已自动回退云端执行".to_string(),
            ),
            Err(_) => (
                ActiveBotExecutionSurface::Cloud,
                "当前由云端托管执行".to_string(),
            ),
        };

        let user_id = self.session_sync.user_id.unwrap_or(0);
        let agent_id = matched_fb
            .map(|fb| fb.agent_id.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                matched_prof
                    .map(|p| p.bot.agent_id.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                matched_reg
                    .map(|b| b.agent_id.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| {
                let un = peer_uname.as_deref().unwrap_or("bot");
                derive_safe_agent_id(None, un, bot_user_id as i64)
            });

        let workspace_path = match surface {
            ActiveBotExecutionSurface::Local => {
                if let Some(ref host) = self.bot_browser.local_fabushi {
                    if bot_user_id as i64 == OFFICIAL_DEFAULT_BOT_USER_ID {
                        Some(
                            host.core_engine()
                                .config()
                                .workspace_root
                                .display()
                                .to_string(),
                        )
                    } else if let Some(inst) = host.get_by_user_id(bot_user_id as i64) {
                        Some(inst.hermes().config().workspace_root.display().to_string())
                    } else {
                        Some(
                            user_local_fabushi_dir(&self.preferences_dir, user_id)
                                .join(&agent_id)
                                .join("workspace")
                                .display()
                                .to_string(),
                        )
                    }
                } else {
                    let base = user_local_fabushi_dir(&self.preferences_dir, user_id);
                    let path = if bot_user_id as i64 == OFFICIAL_DEFAULT_BOT_USER_ID {
                        base.join("workspace")
                    } else {
                        base.join(&agent_id).join("workspace")
                    };
                    Some(path.display().to_string())
                }
            }
            ActiveBotExecutionSurface::Cloud if !locked_to_cloud => Some(format!(
                "cloud://fabushi_agents/users/{user_id}/{agent_id}/workspace"
            )),
            ActiveBotExecutionSurface::Cloud => None,
        };

        let credential_summary = match surface {
            ActiveBotExecutionSurface::Local => {
                let has_local_oauth = self
                    .magpie_local
                    .discovered_items
                    .iter()
                    .any(|s| s.account.active || s.access_token.is_some() || s.codex_oauth.is_some());
                if has_local_oauth {
                    "本机 OAuth / 本地供应商（凭证仅留在本机）".to_string()
                } else {
                    "本机配置的本地 AI 供应商（仅本机使用）".to_string()
                }
            }
            ActiveBotExecutionSurface::Cloud => {
                match self.preferences.cloud_hosting_credential_mode {
                    CloudHostingCredentialMode::PlatformGateway => {
                        "Fabushi 云端计费网关（不含本机 OAuth）".to_string()
                    }
                    CloudHostingCredentialMode::CustomApiKey => {
                        "云端自定义 API Key（不含本机 OAuth）".to_string()
                    }
                    CloudHostingCredentialMode::ExplicitOAuthOptIn => {
                        if self.preferences.allow_cloud_oauth_sync {
                            "已显式开启云端 OAuth 同步".to_string()
                        } else {
                            "Fabushi 云端计费网关（本机 OAuth 仅限本机）".to_string()
                        }
                    }
                }
            }
        };

        Some(ActiveBotExecutionInfo {
            bot_user_id,
            bot_display_name,
            surface,
            preference,
            locked_to_cloud,
            reason,
            workspace_path,
            credential_summary,
        })
    }

    /// Updates and persists a per-bot `BotExecutionMode` (`LocalFirst` vs `CloudOnly`) in
    /// `AppPreferences` (`preferences.json`) and notifies the active chat stage.
    pub(crate) fn set_bot_execution_mode(
        &mut self,
        bot_user_id: u64,
        mode: BotExecutionMode,
        cx: &mut Context<Self>,
    ) {
        if bot_user_id == 0 {
            return;
        }
        self.preferences.set_bot_execution_mode(bot_user_id, mode);
        let prefs_dir = self.preferences_dir.clone();
        if let Err(err) = AppPreferences::update_file_in_dir(&prefs_dir, |prefs| {
            let changed = prefs.set_bot_execution_mode(bot_user_id, mode);
            Ok(((), changed))
        }) {
            eprintln!(
                "[fabushi] WARN: Failed to persist bot_execution_mode for bot {bot_user_id}: {err}"
            );
        }
        self.stage.update(cx, |_, scx| scx.notify());
        cx.notify();
    }


    /// Zero-friction vault & custody bootstrap wired with optional in-memory `PendingAuthVaultBootstrap`.
    /// Silently initializes/unlocks Split-Key V2 or Keychain-Only vaults, upgrades legacy V1 auth,
    /// or starts automatic X25519 Device Trust Ring approval without `/vault-setup` or `/vault-unlock` prompts.
    pub fn bootstrap_local_bot_browser_and_vault_with_auth(
        &mut self,
        auth_bootstrap: Option<PendingAuthVaultBootstrap>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated {
            return;
        }
        let Some(user_id) = self.session_sync.user_id else {
            return;
        };
        self.bot_browser.vault_bootstrap_generation =
            self.bot_browser.vault_bootstrap_generation.wrapping_add(1);
        self.bot_browser.device_sync_poll_generation =
            self.bot_browser.device_sync_poll_generation.wrapping_add(1);
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        self.bot_browser.active_vault_user_id = Some(user_id);
        self.bot_browser.pending_device_sync = None;
        self.bot_browser.vault_custody_status = VaultCustodyStatus::LockedOrUninitialized;
        self.bot_browser.vault_custody_status_note = None;
        self.bot_browser.local_bootstrap_in_progress = true;

        let harness = self.ensure_fabushi_harness();
        let user_browser_dir = harness.bot_browser_dir(Some(user_id));
        let fabushi_dir = harness.local_fabushi_dir(user_id);
        harness.record_runtime_component("bot_browser", &user_browser_dir);
        harness.record_runtime_component("local_fabushi", &fabushi_dir);
        // Eagerly attach the in-process local FabushiBotHost BEFORE any async cloud vault RPCs
        // so Local-First bots execute locally immediately without waiting on cloud vault unlock
        // (and stay operational locally even if the E2EE vault enters AwaitingDeviceApproval or
        // NeedsRecoveryKey).
        if self.bot_browser.local_fabushi.is_none() {
            if let Ok(eager_host) = build_local_fabushi_host_without_browser(
                &fabushi_dir,
                Arc::clone(&self.miniapps.local_bridge_state),
            ) {
                self.attach_local_fabushi_host_with_cx(eager_host, cx);
            }
        }
        let cached_subs = self.magpie_local.discovered_items.clone();
        let Some(fence) = self.capture_client_fence() else {
            self.bot_browser.local_bootstrap_in_progress = false;
            return;
        };
        let fabushi_dir_for_fallback = fabushi_dir.clone();
        let base_url = self.client.http_client.base_url.clone();
        let runtime = self.client.runtime().clone();
        let shared_cef_host = self.ensure_cef_host();
        let local_browser_sync_ctx = self.build_browser_sync_local_context(user_id, cx);

        enum BootstrapOutcome {
            Unlocked(UnlockedVaultRuntimeBundle),
            AwaitingDeviceApproval {
                request_id: String,
                verification_code: String,
                expires_at: i64,
                keypair: DeviceSyncKeypair,
            },
            NeedsRecoveryKey(Option<String>),
            LocalOnlyFallback {
                orchestrator: Arc<BotBrowserOrchestrator>,
                host: Option<Arc<FabushiBotHost>>,
                local_subs: Vec<ClientSubscriptionSyncItem>,
                credential_metas: Vec<CredentialMeta>,
            },
        }

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let fence_task = fence.clone();
            let outcome_res = runtime
                .spawn(async move {
                    let fence = fence_task;
                    let scope_slug = AccountScopeKey::new(&base_url, user_id).slug;
                    let is_new_reg = matches!(
                        auth_bootstrap.as_ref(),
                        Some(PendingAuthVaultBootstrap::SplitKeyV2 {
                            is_new_registration: true,
                            ..
                        })
                    );
                    let mut keyring_key =
                        if use_headless_file_keystore_directly() || is_new_reg {
                            None
                        } else {
                            let dir_for_load = user_browser_dir.clone();
                            let scope_for_load = scope_slug.clone();
                            tokio::task::spawn_blocking(move || {
                                load_device_vault_root_key(&scope_for_load, &dir_for_load)
                            })
                            .await
                            .unwrap_or(None)
                        };

                    if let Some(unlocked_key) = keyring_key.take() {
                        let cloud_env_res = fence
                            .client
                            .get_user_vault_envelope_with_token(&fence.token, fence.client_epoch)
                            .await;
                        fence
                            .client
                            .ensure_pinned_session(fence.client_epoch, &fence.token)
                            .map_err(|e| format!("Session changed during vault bootstrap: {e}"))?;
                        let server_explicitly_empty = cloud_env_res
                            .as_ref()
                            .is_ok_and(|resp| resp.envelope.is_none());
                        if server_explicitly_empty && auth_bootstrap.is_some() {
                            let dir_for_del = user_browser_dir.clone();
                            let scope_for_del = scope_slug.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                delete_device_vault_root_key(&scope_for_del, &dir_for_del);
                            })
                            .await;
                        } else {
                            let existing_env = cloud_env_res.as_ref().ok().and_then(|resp| {
                                resp.envelope.as_ref().map(user_vault_envelope_from_proto)
                            });
                            let unlocked_key = Arc::new(unlocked_key);
                            if existing_env.is_some() {
                                let _ = execute_silent_split_key_upgrade(
                                    &fence,
                                    user_id,
                                    &unlocked_key,
                                    existing_env.as_ref(),
                                    auth_bootstrap.as_ref(),
                                )
                                .await;
                            }
                            let pull_from_cloud = existing_env.is_some();
                            let mut kdf_alg = existing_env.as_ref().map(|e| e.kdf_alg.clone());
                            // Seamlessly upgrade legacy `device_keychain_v2` vaults to `account_key_v1`
                            // so logging in on another device restores logins automatically without
                            // device-approval prompts (never touches `split_key_v2` / `argon2id`).
                            if let Some(ref env) = existing_env {
                                if env.kdf_alg
                                    == bot_browser::e2ee_sync::USER_VAULT_KDF_ALG_DEVICE_KEYCHAIN_V2
                                    && local_browser_sync_ctx.sync_prefs.sync_enabled
                                {
                                    if let Ok(wrap_resp) = fence
                                        .client
                                        .get_user_vault_account_wrap_key_with_token(
                                            &fence.token,
                                            fence.client_epoch,
                                        )
                                        .await
                                    {
                                        if let Ok(wrap_key) =
                                            bot_browser::e2ee_sync::AccountSyncWrapKey::from_b64(
                                                &wrap_resp.wrap_key_b64,
                                            )
                                        {
                                            let env_cl = env.clone();
                                            let key_cl = Arc::clone(&unlocked_key);
                                            if let Ok(Ok(upgraded_env)) =
                                                tokio::task::spawn_blocking(move || {
                                                    UserVaultCrypto::rewrap_root_key_with_account_key(
                                                        user_id,
                                                        &key_cl,
                                                        &env_cl,
                                                        &wrap_key,
                                                    )
                                                })
                                                .await
                                            {
                                                let dto = user_vault_envelope_to_proto(&upgraded_env);
                                                if fence
                                                    .client
                                                    .put_user_vault_envelope_with_token(
                                                        &fence.token,
                                                        fence.client_epoch,
                                                        &dto,
                                                    )
                                                    .await
                                                    .is_ok()
                                                {
                                                    kdf_alg = Some(
                                                        bot_browser::e2ee_sync::USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1
                                                            .to_string(),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            let bundle = finalize_unlocked_vault_runtime(
                                &fence,
                                user_id,
                                &user_browser_dir,
                                &fabushi_dir,
                                Arc::clone(&shared_cef_host),
                                &base_url,
                                &cached_subs,
                                unlocked_key,
                                false,
                                true,
                                false,
                                Vec::new(),
                                None,
                                false,
                                pull_from_cloud,
                                Some(&local_browser_sync_ctx),
                                kdf_alg,
                            )
                            .await?;
                            return Ok::<_, String>(BootstrapOutcome::Unlocked(bundle));
                        }
                    }

                    // Keychain did not yield an unlocked root key (or was stale on fresh server DB).
                    let cloud_env_res = fence
                        .client
                        .get_user_vault_envelope_with_token(&fence.token, fence.client_epoch)
                        .await;
                    fence
                        .client
                        .ensure_pinned_session(fence.client_epoch, &fence.token)
                        .map_err(|e| format!("Session changed during vault bootstrap: {e}"))?;
                    match cloud_env_res {
                        Ok(resp) if resp.envelope.is_none() => match &auth_bootstrap {
                            Some(PendingAuthVaultBootstrap::SplitKeyV2 {
                                split_kek,
                                auth_salt_b64,
                                kdf_params,
                                ..
                            }) => {
                                let kek_clone = split_kek.clone();
                                let salt_clone = auth_salt_b64.clone();
                                let params_copy = *kdf_params;
                                let browser_dir_clone = user_browser_dir.clone();
                                let scope_clone = scope_slug.clone();
                                let (pre_exported, envelope, unlocked_key, recovery_key) =
                                    tokio::task::spawn_blocking(move || -> Result<_, String> {
                                        let pre_exported =
                                            export_unmigrated_local_credentials_if_any(
                                                &browser_dir_clone,
                                                Some(&scope_clone),
                                            );
                                        let (env, key, ek) =
                                            UserVaultCrypto::initialize_with_split_key(
                                                user_id,
                                                &kek_clone,
                                                &salt_clone,
                                                params_copy,
                                            )
                                            .map_err(|e| {
                                                format!("Split-Key vault initialization failed: {e}")
                                            })?;
                                        Ok((pre_exported, env, Arc::new(key), ek))
                                    })
                                    .await
                                    .map_err(|e| format!("vault init join error: {e}"))??;

                                let env_dto = user_vault_envelope_to_proto(&envelope);
                                fence
                                    .client
                                    .put_user_vault_envelope_with_token(
                                        &fence.token,
                                        fence.client_epoch,
                                        &env_dto,
                                    )
                                    .await
                                    .map_err(|e| format!("Failed uploading split_key_v2 envelope: {e}"))?;

                                let _ = execute_silent_split_key_upgrade(
                                    &fence,
                                    user_id,
                                    &unlocked_key,
                                    None,
                                    auth_bootstrap.as_ref(),
                                )
                                .await;

                                let bundle = finalize_unlocked_vault_runtime(
                                    &fence,
                                    user_id,
                                    &user_browser_dir,
                                    &fabushi_dir,
                                    Arc::clone(&shared_cef_host),
                                    &base_url,
                                    &cached_subs,
                                    unlocked_key,
                                    true,
                                    false,
                                    true,
                                    pre_exported,
                                    Some(recovery_key),
                                    true,
                                    false,
                                    Some(&local_browser_sync_ctx),
                                    Some(USER_VAULT_KDF_ALG_SPLIT_KEY_V2.to_string()),
                                )
                                .await?;
                                Ok(BootstrapOutcome::Unlocked(bundle))
                            }
                            Some(PendingAuthVaultBootstrap::PasswordlessDeviceOnly) | None => {
                                // Chrome-style automatic account browser sync for passwordless
                                // logins (Email OTP / Alipay QR / Passkey / OAuth) and restored
                                // sessions: initialize `account_key_v1` backed by the server's
                                // authenticated per-user wrap key so any future device automatically
                                // restores cookies, passwords, history, bookmarks, tabs, and settings.
                                let account_wrap_res = fence
                                    .client
                                    .get_user_vault_account_wrap_key_with_token(
                                        &fence.token,
                                        fence.client_epoch,
                                    )
                                    .await;
                                if let Ok(wrap_resp) = account_wrap_res {
                                    if let Ok(wrap_key) =
                                        AccountSyncWrapKey::from_b64(&wrap_resp.wrap_key_b64)
                                    {
                                        let browser_dir_clone = user_browser_dir.clone();
                                        let scope_clone = scope_slug.clone();
                                        let (pre_exported, envelope, unlocked_key, recovery_key) =
                                            tokio::task::spawn_blocking(
                                                move || -> Result<_, String> {
                                                    let pre_exported =
                                                        export_unmigrated_local_credentials_if_any(
                                                            &browser_dir_clone,
                                                            Some(&scope_clone),
                                                        );
                                                    let (env, key, ek) =
                                                        UserVaultCrypto::initialize_with_account_key(
                                                            user_id,
                                                            &wrap_key,
                                                        )
                                                        .map_err(|e| {
                                                            format!(
                                                                "Account-key vault initialization failed: {e}"
                                                            )
                                                        })?;
                                                    Ok((pre_exported, env, Arc::new(key), ek))
                                                },
                                            )
                                            .await
                                            .map_err(|e| format!("vault init join error: {e}"))??;

                                        let env_dto = user_vault_envelope_to_proto(&envelope);
                                        if fence
                                            .client
                                            .put_user_vault_envelope_with_token(
                                                &fence.token,
                                                fence.client_epoch,
                                                &env_dto,
                                            )
                                            .await
                                            .is_ok()
                                        {
                                            let bundle = finalize_unlocked_vault_runtime(
                                                &fence,
                                                user_id,
                                                &user_browser_dir,
                                                &fabushi_dir,
                                                Arc::clone(&shared_cef_host),
                                                &base_url,
                                                &cached_subs,
                                                unlocked_key,
                                                true,
                                                false,
                                                true,
                                                pre_exported,
                                                Some(recovery_key),
                                                true,
                                                false,
                                                Some(&local_browser_sync_ctx),
                                                Some(USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1.to_string()),
                                            )
                                            .await?;
                                            return Ok(BootstrapOutcome::Unlocked(bundle));
                                        }
                                    }
                                }

                                // Graceful fallback for older servers without `/account-wrap-key`:
                                if matches!(
                                    auth_bootstrap,
                                    Some(PendingAuthVaultBootstrap::PasswordlessDeviceOnly)
                                ) {
                                    let browser_dir_clone = user_browser_dir.clone();
                                    let scope_clone = scope_slug.clone();
                                    let (pre_exported, envelope, unlocked_key, recovery_key) =
                                        tokio::task::spawn_blocking(
                                            move || -> Result<_, String> {
                                                let pre_exported =
                                                    export_unmigrated_local_credentials_if_any(
                                                        &browser_dir_clone,
                                                        Some(&scope_clone),
                                                    );
                                                let (env, key, ek) =
                                                    UserVaultCrypto::initialize_keychain_only(
                                                        user_id,
                                                    )
                                                    .map_err(|e| {
                                                        format!(
                                                            "Device keychain vault initialization failed: {e}"
                                                        )
                                                    })?;
                                                Ok((pre_exported, env, Arc::new(key), ek))
                                            },
                                        )
                                        .await
                                        .map_err(|e| format!("vault init join error: {e}"))??;

                                    let env_dto = user_vault_envelope_to_proto(&envelope);
                                    let kdf_alg = Some(envelope.kdf_alg.clone());
                                    fence
                                        .client
                                        .put_user_vault_envelope_with_token(
                                            &fence.token,
                                            fence.client_epoch,
                                            &env_dto,
                                        )
                                        .await
                                        .map_err(|e| {
                                            format!(
                                                "Failed uploading device_keychain_v2 envelope: {e}"
                                            )
                                        })?;

                                    let bundle = finalize_unlocked_vault_runtime(
                                        &fence,
                                        user_id,
                                        &user_browser_dir,
                                        &fabushi_dir,
                                        Arc::clone(&shared_cef_host),
                                        &base_url,
                                        &cached_subs,
                                        unlocked_key,
                                        true,
                                        false,
                                        true,
                                        pre_exported,
                                        Some(recovery_key),
                                        true,
                                        false,
                                        Some(&local_browser_sync_ctx),
                                        kdf_alg,
                                    )
                                    .await?;
                                    Ok(BootstrapOutcome::Unlocked(bundle))
                                } else {
                                    let scope_clone = scope_slug.clone();
                                    let cef_for_orch = Arc::clone(&shared_cef_host);
                                    let (orch, host, local_subs, metas) =
                                        tokio::task::spawn_blocking(
                                            move || -> Result<_, String> {
                                                let vault = Arc::new(
                                                    open_default_local_vault(
                                                        &user_browser_dir.join("vault.db"),
                                                        &user_browser_dir.join("vault.key"),
                                                        Some(&scope_clone),
                                                    )
                                                    .map_err(|e| {
                                                        format!("local vault open error: {e}")
                                                    })?,
                                                );
                                                let metas =
                                                    collect_credential_metas_from_vault(&vault);
                                                let orch = Arc::new(
                                                    BotBrowserOrchestrator::with_cef_host(
                                                        OrchestratorConfig::new(&user_browser_dir),
                                                        vault,
                                                        cef_for_orch,
                                                    ),
                                                );
                                                let subs = cached_subs;
                                                let host = build_local_fabushi_host(
                                                    &fabushi_dir,
                                                    Arc::clone(&orch),
                                                )
                                                .ok();
                                                Ok((orch, host, subs, metas))
                                            },
                                        )
                                        .await
                                        .map_err(|e| format!("local vault task error: {e}"))??;
                                    Ok(BootstrapOutcome::LocalOnlyFallback {
                                        orchestrator: orch,
                                        host,
                                        local_subs,
                                        credential_metas: metas,
                                    })
                                }
                            }
                        },
                        Ok(resp) => {
                            let env_dto = resp.envelope.expect("checked Some above");
                            let envelope = user_vault_envelope_from_proto(&env_dto);

                            // Chrome-style automatic cross-device unlock for `account_key_v1`:
                            if envelope.kdf_alg == USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1 {
                                if let Ok(wrap_resp) = fence
                                    .client
                                    .get_user_vault_account_wrap_key_with_token(
                                        &fence.token,
                                        fence.client_epoch,
                                    )
                                    .await
                                {
                                    if let Ok(wrap_key) =
                                        AccountSyncWrapKey::from_b64(&wrap_resp.wrap_key_b64)
                                    {
                                        let env_clone = envelope.clone();
                                        let acct_unlock = tokio::task::spawn_blocking(move || {
                                            UserVaultCrypto::unlock_with_account_key(
                                                user_id, &env_clone, &wrap_key,
                                            )
                                        })
                                        .await
                                        .ok()
                                        .and_then(|r| r.ok());

                                        if let Some(unlocked_key) = acct_unlock {
                                            let bundle = finalize_unlocked_vault_runtime(
                                                &fence,
                                                user_id,
                                                &user_browser_dir,
                                                &fabushi_dir,
                                                Arc::clone(&shared_cef_host),
                                                &base_url,
                                                &cached_subs,
                                                Arc::new(unlocked_key),
                                                true,
                                                false,
                                                false,
                                                Vec::new(),
                                                None,
                                                false,
                                                true,
                                                Some(&local_browser_sync_ctx),
                                                Some(USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1.to_string()),
                                            )
                                            .await?;
                                            return Ok(BootstrapOutcome::Unlocked(bundle));
                                        }
                                    }
                                }
                            }

                            if let Some(PendingAuthVaultBootstrap::SplitKeyV2 {
                                split_kek, ..
                            }) = &auth_bootstrap
                            {
                                if matches!(
                                    envelope.kdf_alg.as_str(),
                                    USER_VAULT_KDF_ALG_SPLIT_KEY_V2 | USER_VAULT_KDF_ALG_ARGON2ID
                                ) {
                                    let kek_clone = split_kek.clone();
                                    let env_clone = envelope.clone();
                                    let split_unlock = tokio::task::spawn_blocking(move || {
                                        UserVaultCrypto::unlock_with_split_key(
                                            user_id, &env_clone, &kek_clone,
                                        )
                                    })
                                    .await
                                    .ok()
                                    .and_then(|r| r.ok());

                                    if let Some(unlocked_key) = split_unlock {
                                        let unlocked_arc = Arc::new(unlocked_key);
                                        let _ = execute_silent_split_key_upgrade(
                                            &fence,
                                            user_id,
                                            &unlocked_arc,
                                            Some(&envelope),
                                            auth_bootstrap.as_ref(),
                                        )
                                        .await;

                                        let bundle = finalize_unlocked_vault_runtime(
                                            &fence,
                                            user_id,
                                            &user_browser_dir,
                                            &fabushi_dir,
                                            Arc::clone(&shared_cef_host),
                                            &base_url,
                                            &cached_subs,
                                            unlocked_arc,
                                            true,
                                            false,
                                            false,
                                            Vec::new(),
                                            None,
                                            false,
                                            true,
                                            Some(&local_browser_sync_ctx),
                                            Some(envelope.kdf_alg.clone()),
                                        )
                                        .await?;
                                        return Ok(BootstrapOutcome::Unlocked(bundle));
                                    }
                                }
                            }

                            // Fresh device on passwordless/device_keychain_v2 (or mismatched split-key):
                            // automatically request X25519 Device Trust Ring approval cleanly.
                            let keypair = DeviceSyncKeypair::generate();
                            let body = DeviceSyncRequestBody {
                                device_name: resolve_device_display_name(),
                                device_public_key_b64: keypair.public_key_b64(),
                            };
                            match fence
                                .client
                                .device_sync_request_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    &body,
                                )
                                .await
                            {
                                Ok(sync_resp) => Ok(BootstrapOutcome::AwaitingDeviceApproval {
                                    request_id: sync_resp.request_id,
                                    verification_code: sync_resp.verification_code,
                                    expires_at: sync_resp.expires_at,
                                    keypair,
                                }),
                                Err(e) => Ok(BootstrapOutcome::NeedsRecoveryKey(Some(format!("{e}")))),
                            }
                        }
                        Err(_) => {
                            fence
                                .client
                                .ensure_pinned_session(fence.client_epoch, &fence.token)
                                .map_err(|e| format!("Session changed during vault bootstrap: {e}"))?;
                            let scope_clone = scope_slug.clone();
                            let cef_for_orch = Arc::clone(&shared_cef_host);
                            let (orch, host, local_subs, metas) =
                                tokio::task::spawn_blocking(move || -> Result<_, String> {
                                    let vault = Arc::new(
                                        open_default_local_vault(
                                            &user_browser_dir.join("vault.db"),
                                            &user_browser_dir.join("vault.key"),
                                            Some(&scope_clone),
                                        )
                                        .map_err(|e| format!("local vault open error: {e}"))?,
                                    );
                                    let metas = collect_credential_metas_from_vault(&vault);
                                    let orch = Arc::new(BotBrowserOrchestrator::with_cef_host(
                                        OrchestratorConfig::new(&user_browser_dir),
                                        vault,
                                        cef_for_orch,
                                    ));
                                    let subs = cached_subs;
                                    let host =
                                        build_local_fabushi_host(&fabushi_dir, Arc::clone(&orch))
                                            .ok();
                                    Ok((orch, host, subs, metas))
                                })
                                .await
                                .map_err(|e| format!("local vault task error: {e}"))??;
                            Ok(BootstrapOutcome::LocalOnlyFallback {
                                orchestrator: orch,
                                host,
                                local_subs,
                                credential_metas: metas,
                            })
                        }
                    }
                })
                .await
                .map_err(|e| format!("vault bootstrap join error: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                shell.bot_browser.local_bootstrap_in_progress = false;
                let lang = shell.active_lang_id();
                match outcome_res {
                    Ok(BootstrapOutcome::Unlocked(bundle)) => {
                        shell.apply_unlocked_vault_bundle_to_shell(bundle, cx);
                    }
                    Ok(BootstrapOutcome::AwaitingDeviceApproval {
                        request_id,
                        verification_code,
                        expires_at,
                        keypair,
                    }) => {
                        shell.bot_browser.vault_locked_needs_passphrase = true;
                        shell.bot_browser.vault_custody_status =
                            VaultCustodyStatus::AwaitingDeviceApproval {
                                request_id: request_id.clone(),
                                verification_code: verification_code.clone(),
                                expires_at,
                            };
                        shell.bot_browser.vault_custody_status_note = Some(if lang.starts_with("zh") {
                            format!(
                                "请在已信任设备上核对验证码 {verification_code} 批准同步，或在下方输入恢复密钥解锁"
                            )
                        } else {
                            format!(
                                "Verify code {verification_code} on a trusted device to approve sync, or unlock with your Emergency Kit below"
                            )
                        });
                        shell.bot_browser.pending_device_sync = Some(PendingDeviceSyncSession {
                            request_id: request_id.clone(),
                            verification_code: verification_code.clone(),
                            expires_at,
                            keypair: Some(keypair),
                        });
                        if shell.bot_browser.local_fabushi.is_none() {
                            if let Ok(fallback_host) = build_local_fabushi_host_without_browser(
                                &fabushi_dir_for_fallback,
                                Arc::clone(&shell.miniapps.local_bridge_state),
                            ) {
                                shell.attach_local_fabushi_host_with_cx(fallback_host, cx);
                            }
                        }
                        shell.show_non_chat_toast(
                            if lang.starts_with("zh") {
                                format!("多端同步验证码 {verification_code}：请在已登录设备（设置 → 隐私与安全）批准或输入恢复密钥")
                            } else {
                                format!("Device sync code {verification_code}: approve on a trusted device or unlock in Privacy & Security")
                            },
                            4500,
                            cx,
                        );
                        shell.sync_vault_custody_to_settings(cx);
                        shell.spawn_device_sync_status_poller(request_id, cx);
                    }
                    Ok(BootstrapOutcome::NeedsRecoveryKey(reason)) => {
                        shell.bot_browser.vault_locked_needs_passphrase = true;
                        shell.bot_browser.vault_custody_status =
                            VaultCustodyStatus::NeedsRecoveryKey;
                        let base_note = tr_str(
                            lang,
                            "请在「设置 → 隐私与安全」中输入恢复密钥 EK-... 解锁保管库，或发起多端同步请求",
                            "Enter your Emergency Kit EK-... or request device sync in Settings → Privacy & Security",
                        );
                        let note = match reason {
                            Some(r) => format!("{base_note} ({r})"),
                            None => base_note.to_string(),
                        };
                        shell.bot_browser.vault_custody_status_note = Some(note);
                        if shell.bot_browser.local_fabushi.is_none() {
                            if let Ok(fallback_host) = build_local_fabushi_host_without_browser(
                                &fabushi_dir_for_fallback,
                                Arc::clone(&shell.miniapps.local_bridge_state),
                            ) {
                                shell.attach_local_fabushi_host_with_cx(fallback_host, cx);
                            }
                        }
                        shell.sync_vault_custody_to_settings(cx);
                    }
                    Ok(BootstrapOutcome::LocalOnlyFallback {
                        orchestrator,
                        host,
                        local_subs,
                        credential_metas,
                    }) => {
                        shell.bot_browser.vault_locked_needs_passphrase = false;
                        shell.bot_browser.vault_custody_status =
                            VaultCustodyStatus::LockedOrUninitialized;
                        shell.bot_browser.cached_credential_metas = credential_metas;
                        shell.attach_bot_browser_orchestrator(orchestrator, cx);
                        let merged_subs = if !shell.magpie_local.discovered_items.is_empty() {
                            shell.magpie_local.discovered_items.clone()
                        } else {
                            local_subs
                        };
                        if let Some(existing_host) = shell.bot_browser.local_fabushi.clone() {
                            if !merged_subs.is_empty() {
                                let uid_str = user_id.to_string();
                                let _ = hydrate_local_subscriptions_into_fabushi_for_user(
                                    &existing_host,
                                    &merged_subs,
                                    Some(&uid_str),
                                );
                                shell.bot_browser.hydrated_subscriptions_fingerprint =
                                    Some(discovered_subscriptions_fingerprint(&merged_subs));
                            }
                            shell.sync_local_fabushi_provider_preferences();
                        } else if let Some(h) = host {
                            if !merged_subs.is_empty() {
                                let uid_str = user_id.to_string();
                                let _ = hydrate_local_subscriptions_into_fabushi_for_user(
                                    &h,
                                    &merged_subs,
                                    Some(&uid_str),
                                );
                                shell.bot_browser.hydrated_subscriptions_fingerprint =
                                    Some(discovered_subscriptions_fingerprint(&merged_subs));
                            }
                            shell.attach_local_fabushi_host_with_cx(h, cx);
                        }
                        shell.sync_vault_custody_to_settings(cx);
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(err, 3200, cx);
                    }
                }
                shell.sync_discovered_subscriptions_to_local_fabushi_and_vault(cx);
                shell.sync_active_bot_execution_hud_to_stage(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_unlocked_vault_bundle_to_shell(
        &mut self,
        bundle: UnlockedVaultRuntimeBundle,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id();
        self.bot_browser.local_bootstrap_in_progress = false;
        self.bot_browser.unlocked_vault_key = Some(Arc::clone(&bundle.unlocked_key));
        self.bot_browser.vault_kdf_alg = bundle.kdf_alg;
        self.bot_browser.vault_sync_revision = self
            .bot_browser
            .vault_sync_revision
            .max(bundle.pull_report.latest_revision);
        self.bot_browser.vault_locked_needs_passphrase = false;
        self.bot_browser.vault_custody_status = VaultCustodyStatus::UnlockedAndSynced;
        self.bot_browser.vault_keychain_saved = bundle.keychain_saved;
        self.bot_browser.vault_last_sync_at_ms = Some(current_epoch_ms());
        let pulled_browser_items = bundle.pull_report.passwords_applied
            + bundle.pull_report.cookies_applied
            + bundle.pull_report.browser_sync.session_cookies_applied
            + bundle.pull_report.browser_sync.history_applied
            + bundle.pull_report.browser_sync.bookmarks_applied;
        self.bot_browser.vault_last_sync_count = bundle
            .credential_metas
            .len()
            .max(pulled_browser_items);
        self.bot_browser.pending_device_sync = None;
        self.bot_browser.device_sync_poll_generation =
            self.bot_browser.device_sync_poll_generation.wrapping_add(1);
        self.bot_browser.pending_device_approvals = bundle.pending_approvals;
        self.bot_browser.cached_credential_metas = bundle.credential_metas;

        if let Some(ek) = bundle.recovery_key {
            self.bot_browser.last_recovery_key_notice = Some(ek);
            self.bot_browser.first_creation_banner_open = bundle.is_first_creation;
            self.bot_browser.vault_custody_status_note = Some(
                tr_str(
                    lang,
                    "已生成本次恢复密钥（仅本地可见），建议在下方复制并妥善保存",
                    "Emergency Kit generated locally — copy and store it safely below",
                )
                .to_string(),
            );
        } else {
            self.bot_browser.vault_custody_status_note = None;
        }

        self.attach_bot_browser_orchestrator(bundle.orchestrator, cx);
        let uid_str = self.session_sync.user_id.map(|u| u.to_string());
        let merged_subs = if !self.magpie_local.discovered_items.is_empty() {
            self.magpie_local.discovered_items.clone()
        } else {
            bundle.local_subs
        };
        if let Some(existing_host) = self.bot_browser.local_fabushi.clone() {
            if !merged_subs.is_empty() {
                let _ = hydrate_local_subscriptions_into_fabushi_for_user(
                    &existing_host,
                    &merged_subs,
                    uid_str.as_deref(),
                );
                self.bot_browser.hydrated_subscriptions_fingerprint =
                    Some(discovered_subscriptions_fingerprint(&merged_subs));
            }
            self.sync_local_fabushi_provider_preferences();
        } else if let Some(host) = bundle.host {
            if !merged_subs.is_empty() {
                let _ = hydrate_local_subscriptions_into_fabushi_for_user(
                    &host,
                    &merged_subs,
                    uid_str.as_deref(),
                );
                self.bot_browser.hydrated_subscriptions_fingerprint =
                    Some(discovered_subscriptions_fingerprint(&merged_subs));
            }
            self.attach_local_fabushi_host_with_cx(host, cx);
        }
        self.apply_browser_sync_pull_data_to_ui(bundle.pull_report.browser_sync, cx);
        self.spawn_periodic_browser_sync_loop(cx);
        self.spawn_session_keepalive_loop(cx);
        if !bundle.is_first_creation {
            self.schedule_debounced_browser_sync(
                crate::views::browser::BrowserDataMutationKind::SessionAndHistory,
                cx,
            );
        }
        self.sync_vault_custody_to_settings(cx);
        self.sync_active_bot_execution_hud_to_stage(cx);
    }

    /// Synchronizes current custody status, cached credential metadata (no secrets),
    /// pending device sync approvals, and session Emergency Kit into `SettingsPrivacySecuritySections`.
    pub fn sync_vault_custody_to_settings(&mut self, cx: &mut Context<Self>) {
        let status = self.bot_browser.vault_custody_status.clone();
        let keychain_saved = self.bot_browser.vault_keychain_saved;
        let last_sync_label = self
            .bot_browser
            .vault_last_sync_at_ms
            .map(format_ms_human)
            .filter(|s| !s.is_empty());
        let last_sync_count = self.bot_browser.vault_last_sync_count;
        let sync_revision = self.bot_browser.vault_sync_revision;
        let status_note = self.bot_browser.vault_custody_status_note.clone();
        let session_ek = self.bot_browser.last_recovery_key_notice.clone();
        let pending_reqs = self.bot_browser.pending_device_approvals.clone();
        let saved_creds = self.bot_browser.cached_credential_metas.clone();

        self.settings_router.update(cx, |router, rcx| {
            if let Some(sp) = router.settings_privacy.clone() {
                sp.update(rcx, |sec, scx| {
                    sec.sync_vault_custody_state(
                        status,
                        keychain_saved,
                        last_sync_label,
                        last_sync_count,
                        sync_revision,
                        status_note,
                        session_ek,
                        pending_reqs,
                        saved_creds,
                    );
                    scx.notify();
                });
            }
        });
    }

    /// Polls `/api/v1/user-vault/device-sync/{request_id}/status` until approved/denied/expired
    /// or session changes. Atomically consumes the ephemeral X25519 keypair on approval.
    pub fn spawn_device_sync_status_poller(&mut self, request_id: String, cx: &mut Context<Self>) {
        let Some(user_id) = self.session_sync.user_id else {
            return;
        };
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        self.bot_browser.device_sync_poll_generation =
            self.bot_browser.device_sync_poll_generation.wrapping_add(1);
        let poll_gen = self.bot_browser.device_sync_poll_generation;
        let runtime = self.client.runtime().clone();
        let harness = self.ensure_fabushi_harness();
        let user_browser_dir = harness.bot_browser_dir(Some(user_id));
        let fabushi_dir = harness.local_fabushi_dir(user_id);
        let base_url = self.client.http_client.base_url.clone();
        let cached_subs = self.magpie_local.discovered_items.clone();
        let shared_cef_host = self.ensure_cef_host();
        let local_browser_sync_ctx = self.build_browser_sync_local_context(user_id, cx);
        let poll_interval = if use_headless_file_keystore_directly() {
            Duration::from_millis(120)
        } else {
            Duration::from_secs(2)
        };

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            for _ in 0..300 {
                app.background_executor().timer(poll_interval).await;

                let still_active = weak
                    .update(app, |shell, _| {
                        fence.is_valid(shell)
                            && shell.bot_browser.vault_bootstrap_generation == boot_gen
                            && shell.bot_browser.device_sync_poll_generation == poll_gen
                            && shell.bot_browser.unlocked_vault_key.is_none()
                            && shell.bot_browser.pending_device_sync.as_ref().is_some_and(
                                |p| p.request_id == request_id && p.keypair.is_some(),
                            )
                    })
                    .unwrap_or(false);
                if !still_active {
                    break;
                }

                let status_res = runtime
                    .spawn({
                        let fence = fence.clone();
                        let rid = request_id.clone();
                        async move {
                            fence
                                .client
                                .device_sync_status_with_token(&fence.token, fence.client_epoch, &rid)
                                .await
                        }
                    })
                    .await;

                let resp = match status_res {
                    Ok(Ok(r)) => r,
                    Ok(Err(_)) | Err(_) => continue,
                };

                match resp.status.as_str() {
                    "pending" => continue,
                    "approved" => {
                        let (Some(eph), Some(ct), Some(nonce)) = (
                            resp.approver_ephemeral_pub_b64,
                            resp.encrypted_root_key_b64,
                            resp.nonce_b64,
                        ) else {
                            continue;
                        };
                        let keypair_opt = weak
                            .update(app, |shell, _| {
                                if fence.is_valid(shell)
                                    && shell.bot_browser.vault_bootstrap_generation == boot_gen
                                    && shell.bot_browser.device_sync_poll_generation == poll_gen
                                {
                                    shell
                                        .bot_browser
                                        .pending_device_sync
                                        .as_mut()
                                        .and_then(|p| p.keypair.take())
                                } else {
                                    None
                                }
                            })
                            .ok()
                            .flatten();

                        let Some(keypair) = keypair_opt else {
                            break;
                        };
                        let transfer = DeviceKeyTransfer {
                            approver_ephemeral_pub_b64: eph,
                            encrypted_root_key_b64: ct,
                            nonce_b64: nonce,
                        };

                        let bundle_res = runtime
                            .spawn({
                                let fence = fence.clone();
                                let rid = request_id.clone();
                                let user_browser_dir = user_browser_dir.clone();
                                let fabushi_dir = fabushi_dir.clone();
                                let cef_host = Arc::clone(&shared_cef_host);
                                let base_url = base_url.clone();
                                let cached_subs = cached_subs.clone();
                                let local_browser_sync_ctx = local_browser_sync_ctx.clone();
                                async move {
                                    let unlocked_key = tokio::task::spawn_blocking(move || {
                                        keypair
                                            .open_root_key_transfer(&rid, user_id, &transfer)
                                            .map_err(|e| {
                                                format!("Device sync key unwrap failed: {e}")
                                            })
                                    })
                                    .await
                                    .map_err(|e| format!("device sync unwrap join error: {e}"))??;

                                    finalize_unlocked_vault_runtime(
                                        &fence,
                                        user_id,
                                        &user_browser_dir,
                                        &fabushi_dir,
                                        cef_host,
                                        &base_url,
                                        &cached_subs,
                                        Arc::new(unlocked_key),
                                        true,
                                        false,
                                        false,
                                        Vec::new(),
                                        None,
                                        false,
                                        true,
                                        Some(&local_browser_sync_ctx),
                                        None,
                                    )
                                    .await
                                }
                            })
                            .await
                            .map_err(|e| format!("device sync finalize join error: {e}"))
                            .and_then(|r| r);

                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell)
                                || shell.bot_browser.vault_bootstrap_generation != boot_gen
                                || shell.bot_browser.device_sync_poll_generation != poll_gen
                            {
                                return;
                            }
                            let lang = shell.active_lang_id();
                            match bundle_res {
                                Ok(bundle) => {
                                    shell.apply_unlocked_vault_bundle_to_shell(bundle, cx);
                                    shell.show_non_chat_toast(
                                        tr_str(
                                            lang,
                                            "新设备同步已批准，安全保管库已自动解锁并同步",
                                            "Device sync approved — vault unlocked & synced automatically",
                                        ),
                                        3500,
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    shell.bot_browser.pending_device_sync = None;
                                    shell.bot_browser.vault_custody_status =
                                        VaultCustodyStatus::NeedsRecoveryKey;
                                    shell.bot_browser.vault_custody_status_note = Some(err.clone());
                                    shell.show_non_chat_toast(err, 3500, cx);
                                    shell.sync_vault_custody_to_settings(cx);
                                }
                            }
                            cx.notify();
                        });
                        break;
                    }
                    "denied" | "expired" | "consumed" => {
                        let status_str = resp.status.clone();
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell)
                                || shell.bot_browser.vault_bootstrap_generation != boot_gen
                                || shell.bot_browser.device_sync_poll_generation != poll_gen
                            {
                                return;
                            }
                            let lang = shell.active_lang_id();
                            shell.bot_browser.pending_device_sync = None;
                            shell.bot_browser.vault_custody_status =
                                VaultCustodyStatus::NeedsRecoveryKey;
                            shell.bot_browser.vault_custody_status_note = Some(if lang.starts_with("zh") {
                                format!("设备同步请求已结束（{status_str}），可重新发起请求或输入恢复密钥解锁")
                            } else {
                                format!("Device sync request ended ({status_str}). Retry request or enter Emergency Kit.")
                            });
                            shell.sync_vault_custody_to_settings(cx);
                            cx.notify();
                        });
                        break;
                    }
                    _ => continue,
                }
            }
        })
        .detach();
    }

    /// Fetches pending X25519 device sync approval requests and refreshes cached credential metadata.
    pub fn refresh_pending_device_sync_requests(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let orch = self.bot_browser.orchestrator.clone();
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let fence_task = fence.clone();
            let (rows, metas_opt) = runtime
                .spawn(async move {
                    let rows = fetch_pending_device_sync_rows(&fence_task).await;
                    let metas_opt = if let Some(orch_ref) = orch {
                        tokio::task::spawn_blocking(move || {
                            collect_credential_metas_from_vault(orch_ref.vault())
                        })
                        .await
                        .ok()
                    } else {
                        None
                    };
                    (rows, metas_opt)
                })
                .await
                .unwrap_or_default();

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                shell.bot_browser.pending_device_approvals = rows;
                if let Some(metas) = metas_opt {
                    shell.bot_browser.cached_credential_metas = metas;
                }
                shell.sync_vault_custody_to_settings(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Initiates (or retries) an X25519 Device Trust Ring sync request from Settings → Privacy & Security.
    pub fn initiate_device_sync_request_from_settings(&mut self, cx: &mut Context<Self>) {
        if self.session_sync.user_id.is_none() {
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let keypair = DeviceSyncKeypair::generate();
            let req_body = DeviceSyncRequestBody {
                device_name: resolve_device_display_name(),
                device_public_key_b64: keypair.public_key_b64(),
            };
            let fence_task = fence.clone();
            let res = runtime
                .spawn(async move {
                    fence_task
                        .client
                        .device_sync_request_with_token(
                            &fence_task.token,
                            fence_task.client_epoch,
                            &req_body,
                        )
                        .await
                })
                .await
                .map_err(|e| format!("device sync task join error: {e}"))
                .and_then(|r| r.map_err(|e| format!("Failed creating device sync request: {e}")));

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                let lang = shell.active_lang_id();
                match res {
                    Ok(sync_resp) => {
                        shell.bot_browser.vault_locked_needs_passphrase = true;
                        shell.bot_browser.vault_custody_status =
                            VaultCustodyStatus::AwaitingDeviceApproval {
                                request_id: sync_resp.request_id.clone(),
                                verification_code: sync_resp.verification_code.clone(),
                                expires_at: sync_resp.expires_at,
                            };
                        shell.bot_browser.vault_custody_status_note =
                            Some(if lang.starts_with("zh") {
                                format!(
                                    "已发送设备同步请求，请在可信设备核对验证码 {}",
                                    sync_resp.verification_code
                                )
                            } else {
                                format!(
                                    "Device sync requested — verify code {} on a trusted device",
                                    sync_resp.verification_code
                                )
                            });
                        shell.bot_browser.pending_device_sync = Some(PendingDeviceSyncSession {
                            request_id: sync_resp.request_id.clone(),
                            verification_code: sync_resp.verification_code,
                            expires_at: sync_resp.expires_at,
                            keypair: Some(keypair),
                        });
                        shell.sync_vault_custody_to_settings(cx);
                        shell.spawn_device_sync_status_poller(sync_resp.request_id, cx);
                    }
                    Err(err) => {
                        shell.bot_browser.vault_custody_status_note = Some(err.clone());
                        shell.show_non_chat_toast(err, 3200, cx);
                        shell.sync_vault_custody_to_settings(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Unlocks the cloud E2EE vault using an Emergency Kit submitted in Settings → Privacy & Security.
    pub fn unlock_vault_with_recovery_key_from_settings(
        &mut self,
        recovery_key: Zeroizing<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(user_id) = self.session_sync.user_id else {
            return;
        };
        if !self.is_authenticated {
            return;
        }
        self.execute_local_vault_unlock(user_id, None, Some(recovery_key), None, cx);
    }

    /// Approves a pending X25519 Device Trust Ring sync request by sealing our `UnlockedUserVaultKey`
    /// with an ephemeral X25519 ECDH key for the target device's public key.
    pub fn approve_device_sync_request_from_settings(
        &mut self,
        request_id: String,
        device_public_key_b64: String,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id();
        let (Some(unlocked_key), Some(user_id)) = (
            self.bot_browser.unlocked_vault_key.clone(),
            self.session_sync.user_id,
        ) else {
            self.show_non_chat_toast(
                tr_str(
                    lang,
                    "请先解锁本机保管库后再批准其他设备同步",
                    "Unlock this device's vault before approving another device",
                ),
                3200,
                cx,
            );
            return;
        };
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let fence_task = fence.clone();
            let res = runtime
                .spawn(async move {
                    let rid_seal = request_id.clone();
                    let transfer = tokio::task::spawn_blocking(move || {
                        DeviceSyncKeypair::seal_root_key_for_device(
                            &rid_seal,
                            user_id,
                            &unlocked_key,
                            &device_public_key_b64,
                        )
                        .map_err(|e| format!("Failed sealing vault root key for device: {e}"))
                    })
                    .await
                    .map_err(|e| format!("seal task join error: {e}"))??;

                    let req = ApproveDeviceSyncRequest {
                        approver_ephemeral_pub_b64: transfer.approver_ephemeral_pub_b64,
                        encrypted_root_key_b64: transfer.encrypted_root_key_b64,
                        nonce_b64: transfer.nonce_b64,
                    };
                    fence_task
                        .client
                        .device_sync_approve_with_token(
                            &fence_task.token,
                            fence_task.client_epoch,
                            &request_id,
                            &req,
                        )
                        .await
                        .map_err(|e| format!("Failed approving device sync: {e}"))?;
                    let pending = fetch_pending_device_sync_rows(&fence_task).await;
                    Ok::<_, String>((request_id, pending))
                })
                .await
                .map_err(|e| format!("approve task join error: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                let lang = shell.active_lang_id();
                match res {
                    Ok((_rid, pending)) => {
                        shell.bot_browser.pending_device_approvals = pending;
                        shell.show_non_chat_toast(
                            tr_str(lang, "已批准设备同步请求", "Approved device sync request"),
                            2800,
                            cx,
                        );
                    }
                    Err(err) => {
                        shell.bot_browser.vault_custody_status_note = Some(err.clone());
                        shell.show_non_chat_toast(err, 3200, cx);
                    }
                }
                shell.sync_vault_custody_to_settings(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Denies a pending X25519 Device Trust Ring sync request.
    pub fn deny_device_sync_request_from_settings(
        &mut self,
        request_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let fence_task = fence.clone();
            let res = runtime
                .spawn(async move {
                    fence_task
                        .client
                        .device_sync_deny_with_token(
                            &fence_task.token,
                            fence_task.client_epoch,
                            &request_id,
                        )
                        .await
                        .map_err(|e| format!("Failed denying device sync: {e}"))?;
                    let pending = fetch_pending_device_sync_rows(&fence_task).await;
                    Ok::<_, String>(pending)
                })
                .await
                .map_err(|e| format!("deny task join error: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                let lang = shell.active_lang_id();
                match res {
                    Ok(pending) => {
                        shell.bot_browser.pending_device_approvals = pending;
                        shell.show_non_chat_toast(
                            tr_str(lang, "已拒绝设备同步请求", "Denied device sync request"),
                            2400,
                            cx,
                        );
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(err, 3200, cx);
                    }
                }
                shell.sync_vault_custody_to_settings(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Updates `ReusePolicy` locally for `credential_id`, re-seals & uploads to E2EE vault if unlocked,
    /// and refreshes Settings metadata without ever exposing credential secrets.
    pub fn toggle_credential_auto_reuse_from_settings(
        &mut self,
        credential_id: String,
        allow_auto_reuse: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(orch) = self.bot_browser.orchestrator.clone() else {
            return;
        };
        let policy = if allow_auto_reuse {
            ReusePolicy::AutoReuse
        } else {
            ReusePolicy::ConfirmEveryTime
        };
        let unlocked_key = self.bot_browser.unlocked_vault_key.clone();
        let user_id_opt = self.session_sync.user_id;
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let mut known_rev = self.bot_browser.vault_sync_revision;
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let fence_task = fence.clone();
            let res = runtime
                .spawn(async move {
                    let orch_update = Arc::clone(&orch);
                    let cid_update = credential_id.clone();
                    let metas = tokio::task::spawn_blocking(move || -> Result<_, String> {
                        orch_update
                            .vault()
                            .update_reuse_policy(&cid_update, policy)
                            .map_err(|e| format!("Failed updating reuse policy: {e}"))?;
                        Ok(collect_credential_metas_from_vault(orch_update.vault()))
                    })
                    .await
                    .map_err(|e| format!("reuse update join error: {e}"))??;

                    let mut pushed_rev = None;
                    if let (Some(key), Some(uid)) = (unlocked_key, user_id_opt) {
                        let orch_exp = Arc::clone(&orch);
                        let cid_exp = credential_id.clone();
                        if let Ok(Ok(record)) = tokio::task::spawn_blocking(move || {
                            orch_exp.vault().export_for_sync(&cid_exp)
                        })
                        .await
                        {
                            if let Ok(bytes) = serde_json::to_vec(&record).map(Zeroizing::new) {
                                if let Ok(rev) = seal_and_put_vault_item_pinned(
                                    &fence_task.client,
                                    &fence_task.token,
                                    fence_task.client_epoch,
                                    &key,
                                    uid,
                                    UserVaultCategory::Password,
                                    &credential_id,
                                    &bytes,
                                    &mut known_rev,
                                )
                                .await
                                {
                                    pushed_rev = Some(rev);
                                }
                            }
                        }
                    }
                    Ok::<_, String>((metas, pushed_rev))
                })
                .await
                .map_err(|e| format!("toggle task join error: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                match res {
                    Ok((metas, pushed_rev)) => {
                        shell.bot_browser.cached_credential_metas = metas;
                        if let Some(rev) = pushed_rev {
                            shell.bot_browser.vault_sync_revision =
                                shell.bot_browser.vault_sync_revision.max(rev);
                        }
                        shell.sync_vault_custody_to_settings(cx);
                        shell.sync_browser_settings_view(cx);
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(err, 3200, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Deletes a saved site credential locally and emits an E2EE tombstone upstream if cloud vault is unlocked.
    pub fn delete_credential_from_settings(
        &mut self,
        credential_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(orch) = self.bot_browser.orchestrator.clone() else {
            return;
        };
        let unlocked_key = self.bot_browser.unlocked_vault_key.clone();
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let fence_task = fence.clone();
            let res = runtime
                .spawn(async move {
                    let orch_del = Arc::clone(&orch);
                    let cid_del = credential_id.clone();
                    let metas = tokio::task::spawn_blocking(move || -> Result<_, String> {
                        orch_del
                            .vault()
                            .delete_credential_if_exists(&cid_del)
                            .map_err(|e| format!("Failed deleting local credential: {e}"))?;
                        Ok(collect_credential_metas_from_vault(orch_del.vault()))
                    })
                    .await
                    .map_err(|e| format!("delete task join error: {e}"))??;

                    let mut deleted_rev = None;
                    if unlocked_key.is_some() {
                        if let Ok(resp) = fence_task
                            .client
                            .delete_user_vault_item_with_token(
                                &fence_task.token,
                                fence_task.client_epoch,
                                USER_VAULT_CATEGORY_PASSWORD,
                                &credential_id,
                                None,
                            )
                            .await
                        {
                            deleted_rev = Some(resp.revision);
                        }
                    }
                    Ok::<_, String>((metas, deleted_rev))
                })
                .await
                .map_err(|e| format!("delete task join error: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                let lang = shell.active_lang_id();
                match res {
                    Ok((metas, deleted_rev)) => {
                        shell.bot_browser.vault_last_sync_count = metas.len();
                        shell.bot_browser.cached_credential_metas = metas;
                        if let Some(rev) = deleted_rev {
                            shell.bot_browser.vault_sync_revision =
                                shell.bot_browser.vault_sync_revision.max(rev);
                        }
                        shell.sync_vault_custody_to_settings(cx);
                        shell.sync_browser_settings_view(cx);
                        shell.show_non_chat_toast(
                            tr_str(
                                lang,
                                "已从保管库移除该站点凭据",
                                "Removed credential from vault",
                            ),
                            2400,
                            cx,
                        );
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(err, 3200, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn emit_local_vault_toast(
        &mut self,
        origin_chat_opt: Option<u64>,
        text: impl Into<String>,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        if let Some(cid) = origin_chat_opt {
            let in_origin_chat = self.is_authenticated
                && self.active_panel == ActiveWorkspacePanel::Chats
                && !(self.theme_state.palette.is_apple_style()
                    && self.sidebar.read(cx).is_plus_menu_open)
                && self.stage.read(cx).active_chat_id == Some(cid);
            if in_origin_chat {
                self.show_chat_toast(cid, text, duration_ms, cx);
            }
        } else {
            self.show_non_chat_toast(text, duration_ms, cx);
        }
    }

    /// Intercepts `/vault-setup`, `/vault-unlock`, `/vault-recover`, `/vault-sync` strictly locally
    /// before chat stage insertion or `send_message_durable` — NEVER sends passphrases or recovery keys to cloud.
    pub fn try_handle_local_vault_command(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(cmd) = parse_local_vault_command(text) else {
            return false;
        };
        if !self.require_auth_or_prompt_login(
            "登录后即可操作安全保险库",
            "Sign in before running vault commands",
            cx,
        ) {
            return true;
        }
        let Some(user_id) = self.session_sync.user_id else {
            return true;
        };
        let active_chat_opt = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );

        match cmd {
            LocalVaultCommand::UsageError { message } => {
                self.emit_local_vault_toast(active_chat_opt, message.clone(), 2800, cx);
                self.append_local_vault_notice(active_chat_opt, "vault_usage", message, cx);
                cx.notify();
            }
            LocalVaultCommand::Setup { passphrase } => {
                self.execute_local_vault_setup(user_id, passphrase, active_chat_opt, cx);
            }
            LocalVaultCommand::Unlock { passphrase } => {
                self.execute_local_vault_unlock(
                    user_id,
                    Some(passphrase),
                    None,
                    active_chat_opt,
                    cx,
                );
            }
            LocalVaultCommand::Recover { recovery_key } => {
                self.execute_local_vault_unlock(
                    user_id,
                    None,
                    Some(recovery_key),
                    active_chat_opt,
                    cx,
                );
            }
            LocalVaultCommand::Sync => {
                self.execute_local_vault_sync(user_id, active_chat_opt, cx);
            }
        }
        true
    }

    fn execute_local_vault_setup(
        &mut self,
        user_id: u64,
        passphrase: Zeroizing<String>,
        active_chat_opt: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id();
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let harness = self.ensure_fabushi_harness();
        let user_browser_dir = harness.bot_browser_dir(Some(user_id));
        let fabushi_dir = harness.local_fabushi_dir(user_id);
        let existing_orch = self.bot_browser.orchestrator.clone();
        let existing_fabushi = self.bot_browser.local_fabushi.clone();
        let cached_subs = self.magpie_local.discovered_items.clone();
        let base_url = self.client.http_client.base_url.clone();
        let scope_slug = AccountScopeKey::new(&base_url, user_id).slug;
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let runtime = self.client.runtime().clone();
        let shared_cef_host = self.ensure_cef_host();

        self.emit_local_vault_toast(
            active_chat_opt,
            tr_str(
                lang,
                "正在初始化端到端加密保险库…",
                "Initializing E2EE user vault…",
            ),
            2200,
            cx,
        );

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let setup_res = runtime
                .spawn_blocking(move || -> Result<_, String> {
                let vault_db_path = user_browser_dir.join("vault.db");
                let fallback_key_path = user_browser_dir.join("vault.key");
                let pre_exported = if let Some(ref orch) = existing_orch {
                    orch.vault().export_all_for_sync().unwrap_or_default()
                } else if vault_db_path.exists() {
                    open_default_local_vault(&vault_db_path, &fallback_key_path, Some(&scope_slug))
                        .and_then(|v| v.export_all_for_sync())
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };

                let kdf_params = if use_headless_file_keystore_directly() {
                    Argon2KdfParams::fast_for_tests()
                } else {
                    Argon2KdfParams::default()
                };
                let (unlocked_key, envelope, recovery_key) =
                    UserVaultCrypto::initialize_new(user_id, passphrase.as_str(), kdf_params)
                        .map_err(|e| format!("Vault crypto setup failed: {e}"))?;
                drop(passphrase);

                let keychain_saved =
                    save_device_vault_root_key(&scope_slug, &user_browser_dir, &unlocked_key);

                let vault = Arc::new(
                    open_vault_with_e2ee_key_preserving(
                        &vault_db_path,
                        &unlocked_key,
                        pre_exported,
                        true,
                    )
                    .map_err(|e| format!("Failed opening E2EE vault DB: {e}"))?,
                );
                let metas = collect_credential_metas_from_vault(&vault);
                let orch = Arc::new(BotBrowserOrchestrator::with_cef_host(
                    OrchestratorConfig::new(&user_browser_dir),
                    Arc::clone(&vault),
                    shared_cef_host,
                ));
                let host = build_local_fabushi_host(&fabushi_dir, Arc::clone(&orch))?;
                let subs = cached_subs;
                let uid_str = user_id.to_string();
                if !subs.is_empty() {
                    hydrate_local_subscriptions_into_fabushi_for_user(&host, &subs, Some(&uid_str));
                } else if let Some(ref prev_host) = existing_fabushi {
                    let prev_user_router = prev_host.core_engine().providers_for_user(&uid_str);
                    host.core_engine()
                        .providers_for_user(&uid_str)
                        .sync_from_router(&prev_user_router);
                    host.core_engine().persist_user_providers_state(&uid_str);
                    host.sync_all_providers();
                }
                Ok((
                    Arc::new(unlocked_key),
                    envelope,
                    recovery_key,
                    vault,
                    orch,
                    host,
                    subs,
                    user_browser_dir.join("profiles"),
                    keychain_saved,
                    metas,
                ))
            })
            .await
            .map_err(|e| format!("vault setup task join error: {e}"))
            .and_then(|r| r);

            let (
                unlocked_key,
                envelope,
                recovery_key,
                vault,
                orch,
                host,
                subs,
                profiles_root,
                keychain_saved,
                credential_metas,
            ) = match setup_res {
                Ok(v) => v,
                Err(err) => {
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell)
                            || shell.bot_browser.vault_bootstrap_generation != boot_gen
                        {
                            return;
                        }
                        shell.emit_local_vault_toast(active_chat_opt, err.clone(), 3500, cx);
                        shell.append_local_vault_notice(active_chat_opt, "vault_err", err, cx);
                        cx.notify();
                    });
                    return;
                }
            };

            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let env_dto = user_vault_envelope_to_proto(&envelope);
            let fence_task = fence.clone();
            let sync_res = runtime
                .spawn({
                    let unlocked_key = Arc::clone(&unlocked_key);
                    async move {
                        fence_task
                            .client
                            .put_user_vault_envelope_with_token(
                                &fence_task.token,
                                fence_task.client_epoch,
                                &env_dto,
                            )
                            .await
                            .map_err(|e| format!("Failed uploading vault envelope: {e}"))?;
                        let mut known_rev = fence_task
                            .client
                            .pull_user_vault_items_with_token(
                                &fence_task.token,
                                fence_task.client_epoch,
                                None,
                                None,
                            )
                            .await
                            .map(|r| r.latest_revision)
                            .unwrap_or(0);
                        push_all_local_vault_items_pinned(
                            &fence_task.client,
                            &fence_task.token,
                            fence_task.client_epoch,
                            &unlocked_key,
                            user_id,
                            &vault,
                            &profiles_root,
                            None,
                            &mut known_rev,
                        )
                        .await
                    }
                })
                .await
                .map_err(|e| format!("vault sync task join error: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                let lang = shell.active_lang_id();
                match sync_res {
                    Ok(report) => {
                        shell.bot_browser.unlocked_vault_key = Some(unlocked_key);
                        shell.bot_browser.vault_sync_revision = report.latest_revision;
                        shell.bot_browser.vault_locked_needs_passphrase = false;
                        shell.bot_browser.vault_custody_status =
                            VaultCustodyStatus::UnlockedAndSynced;
                        shell.bot_browser.vault_keychain_saved = keychain_saved;
                        shell.bot_browser.vault_last_sync_at_ms = Some(current_epoch_ms());
                        shell.bot_browser.vault_last_sync_count =
                            credential_metas.len().max(report.passwords_pushed + report.cookies_pushed);
                        shell.bot_browser.cached_credential_metas = credential_metas;
                        shell.bot_browser.last_recovery_key_notice = Some(recovery_key.clone());
                        shell.bot_browser.first_creation_banner_open = true;
                        shell.bot_browser.pending_device_sync = None;
                        shell.bot_browser.device_sync_poll_generation =
                            shell.bot_browser.device_sync_poll_generation.wrapping_add(1);
                        if !subs.is_empty() {
                            shell.bot_browser.hydrated_subscriptions_fingerprint =
                                Some(discovered_subscriptions_fingerprint(&subs));
                        }
                        shell.attach_bot_browser_orchestrator(orch, cx);
                        shell.attach_local_fabushi_host_with_cx(host, cx);
                        shell.sync_vault_custody_to_settings(cx);

                        let notice = if lang.starts_with("zh") {
                            format!(
                                "端到端加密保险库已启用并同步（密码 {} / Cookie {}）。\n请妥善保存一次性恢复密钥（仅本地显示，绝不上传云端）：\n{}",
                                report.passwords_pushed, report.cookies_pushed, recovery_key.as_str()
                            )
                        } else {
                            format!(
                                "E2EE Vault enabled & synced ({} password(s), {} cookie profile(s)).\nSave your one-time Recovery Key (local-only, NEVER uploaded):\n{}",
                                report.passwords_pushed, report.cookies_pushed, recovery_key.as_str()
                            )
                        };
                        shell.append_local_vault_notice(
                            active_chat_opt,
                            "vault_recovery_key",
                            notice,
                            cx,
                        );
                        shell.emit_local_vault_toast(
                            active_chat_opt,
                            tr_str(
                                lang,
                                "端到端加密保险库已启用，请保存本地显示的一次性恢复密钥",
                                "E2EE Vault enabled — save the local one-time Recovery Key",
                            ),
                            4500,
                            cx,
                        );
                    }
                    Err(err) => {
                        shell.emit_local_vault_toast(active_chat_opt, err.clone(), 3500, cx);
                        shell.append_local_vault_notice(active_chat_opt, "vault_err", err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn execute_local_vault_unlock(
        &mut self,
        user_id: u64,
        passphrase: Option<Zeroizing<String>>,
        recovery_key: Option<Zeroizing<String>>,
        active_chat_opt: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id();
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let harness = self.ensure_fabushi_harness();
        let user_browser_dir = harness.bot_browser_dir(Some(user_id));
        let fabushi_dir = harness.local_fabushi_dir(user_id);
        harness.record_runtime_component("bot_browser", &user_browser_dir);
        harness.record_runtime_component("local_fabushi", &fabushi_dir);
        let cached_subs = self.magpie_local.discovered_items.clone();
        let base_url = self.client.http_client.base_url.clone();
        let scope_slug = AccountScopeKey::new(&base_url, user_id).slug;
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let runtime = self.client.runtime().clone();
        let shared_cef_host = self.ensure_cef_host();
        let local_browser_sync_ctx = self.build_browser_sync_local_context(user_id, cx);

        self.emit_local_vault_toast(
            active_chat_opt,
            tr_str(
                lang,
                "正在本地解锁并解密同步数据…",
                "Unlocking & decrypting vault locally…",
            ),
            2200,
            cx,
        );

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let env_res = runtime
                .spawn({
                    let fence = fence.clone();
                    async move {
                        fence
                            .client
                            .get_user_vault_envelope_with_token(&fence.token, fence.client_epoch)
                            .await
                    }
                })
                .await
                .map_err(|e| format!("envelope fetch task error: {e}"))
                .and_then(|r| r.map_err(|e| format!("Failed fetching cloud vault envelope: {e}")));

            let envelope_dto = match env_res {
                Ok(resp) => match resp.envelope {
                    Some(env) => env,
                    None => {
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell)
                                || shell.bot_browser.vault_bootstrap_generation != boot_gen
                            {
                                return;
                            }
                            let msg = tr_str(
                                shell.active_lang_id(),
                                "云端尚未创建加密保险库，将在下次密码或扫码登录时自动初始化，也可在「设置 → 隐私与安全」查看状态",
                                "No cloud vault envelope found yet. It will initialize automatically on password sign-in, or inspect status in Settings → Privacy & Security.",
                            )
                            .to_string();
                            shell.emit_local_vault_toast(active_chat_opt, msg.clone(), 3200, cx);
                            shell.append_local_vault_notice(active_chat_opt, "vault_no_env", msg, cx);
                            cx.notify();
                        });
                        return;
                    }
                },
                Err(err) => {
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell)
                            || shell.bot_browser.vault_bootstrap_generation != boot_gen
                        {
                            return;
                        }
                        shell.emit_local_vault_toast(active_chat_opt, err.clone(), 3200, cx);
                        shell.append_local_vault_notice(active_chat_opt, "vault_err", err, cx);
                        cx.notify();
                    });
                    return;
                }
            };

            let envelope = user_vault_envelope_from_proto(&envelope_dto);
            let envelope_kdf_alg = Some(envelope.kdf_alg.clone());
            let unlock_res = runtime
                .spawn_blocking(move || -> Result<_, String> {
                let unlocked = if let Some(pw) = passphrase {
                    let res = UserVaultCrypto::unlock_with_passphrase(user_id, pw.as_str(), &envelope);
                    drop(pw);
                    res
                } else if let Some(rk) = recovery_key {
                    let res =
                        UserVaultCrypto::unlock_with_recovery_key(user_id, rk.as_str(), &envelope);
                    drop(rk);
                    res
                } else {
                    return Err("Missing passphrase or recovery key".to_string());
                }
                .map_err(|e| format!("Vault unlock failed: {e}"))?;

                let keychain_saved =
                    save_device_vault_root_key(&scope_slug, &user_browser_dir, &unlocked);

                let vault_db_path = user_browser_dir.join("vault.db");
                let vault = Arc::new(
                    open_vault_with_e2ee_key_preserving(
                        &vault_db_path,
                        &unlocked,
                        Vec::new(),
                        false,
                    )
                    .map_err(|e| format!("Failed opening unlocked vault DB: {e}"))?,
                );
                let orch = Arc::new(BotBrowserOrchestrator::with_cef_host(
                    OrchestratorConfig::new(&user_browser_dir),
                    Arc::clone(&vault),
                    shared_cef_host,
                ));
                let host = build_local_fabushi_host(&fabushi_dir, Arc::clone(&orch))?;
                let local_subs = cached_subs;
                Ok((
                    Arc::new(unlocked),
                    vault,
                    orch,
                    host,
                    local_subs,
                    user_browser_dir.join("profiles"),
                    keychain_saved,
                ))
            })
            .await
            .map_err(|e| format!("vault unlock task error: {e}"))
            .and_then(|r| r);

            let (unlocked_key, vault, orch, host, local_subs, profiles_root, keychain_saved) = match unlock_res {
                Ok(v) => v,
                Err(err) => {
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell)
                            || shell.bot_browser.vault_bootstrap_generation != boot_gen
                        {
                            return;
                        }
                        shell.bot_browser.vault_custody_status_note = Some(err.clone());
                        shell.emit_local_vault_toast(active_chat_opt, err.clone(), 3500, cx);
                        shell.append_local_vault_notice(active_chat_opt, "vault_err", err, cx);
                        shell.sync_vault_custody_to_settings(cx);
                        cx.notify();
                    });
                    return;
                }
            };

            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let pull_res = runtime
                .spawn({
                    let fence = fence.clone();
                    let unlocked_key = Arc::clone(&unlocked_key);
                    let vault = Arc::clone(&vault);
                    let local_browser_sync_ctx = local_browser_sync_ctx.clone();
                    async move {
                        let report = pull_and_apply_user_vault_items_with_context(
                            &fence.client,
                            Some((&fence.token, fence.client_epoch)),
                            &unlocked_key,
                            user_id,
                            &vault,
                            &profiles_root,
                            0,
                            Some(&local_browser_sync_ctx),
                        )
                        .await?;
                        let pending = fetch_pending_device_sync_rows(&fence).await;
                        let metas = tokio::task::spawn_blocking(move || {
                            collect_credential_metas_from_vault(&vault)
                        })
                        .await
                        .unwrap_or_default();
                        Ok::<_, String>((report, metas, pending))
                    }
                })
                .await
                .map_err(|e| format!("vault pull task error: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                let lang = shell.active_lang_id();
                match pull_res {
                    Ok((report, credential_metas, pending_approvals)) => {
                        let uid_str = user_id.to_string();
                        let mut oauth_hydrated = 0usize;
                        if !local_subs.is_empty() {
                            let local_cnt = hydrate_local_subscriptions_into_fabushi_for_user(
                                &host,
                                &local_subs,
                                Some(&uid_str),
                            );
                            oauth_hydrated = local_cnt;
                            shell.bot_browser.hydrated_subscriptions_fingerprint =
                                Some(discovered_subscriptions_fingerprint(&local_subs));
                        }
                        shell.bot_browser.unlocked_vault_key = Some(unlocked_key);
                        shell.bot_browser.vault_kdf_alg = envelope_kdf_alg;
                        shell.bot_browser.vault_sync_revision = report.latest_revision;
                        shell.bot_browser.vault_locked_needs_passphrase = false;
                        shell.bot_browser.vault_custody_status =
                            VaultCustodyStatus::UnlockedAndSynced;
                        shell.bot_browser.vault_keychain_saved = keychain_saved;
                        shell.bot_browser.vault_last_sync_at_ms = Some(current_epoch_ms());
                        let pulled_browser_items = report.passwords_applied
                            + report.cookies_applied
                            + report.browser_sync.session_cookies_applied
                            + report.browser_sync.history_applied
                            + report.browser_sync.bookmarks_applied;
                        shell.bot_browser.vault_last_sync_count = credential_metas
                            .len()
                            .max(pulled_browser_items);
                        shell.bot_browser.vault_custody_status_note = None;
                        shell.bot_browser.pending_device_sync = None;
                        shell.bot_browser.device_sync_poll_generation =
                            shell.bot_browser.device_sync_poll_generation.wrapping_add(1);
                        shell.bot_browser.pending_device_approvals = pending_approvals;
                        shell.bot_browser.cached_credential_metas = credential_metas;
                        shell.attach_bot_browser_orchestrator(orch, cx);
                        shell.attach_local_fabushi_host_with_cx(host, cx);
                        let history_cnt = report.browser_sync.history_applied;
                        let bookmarks_cnt = report.browser_sync.bookmarks_applied;
                        shell.apply_browser_sync_pull_data_to_ui(report.browser_sync, cx);
                        shell.spawn_periodic_browser_sync_loop(cx);
                        shell.spawn_session_keepalive_loop(cx);
                        shell.sync_vault_custody_to_settings(cx);

                        let msg = if lang.starts_with("zh") {
                            format!(
                                "加密保险库已解锁并同步：导入 {} 条密码、{} 个登录会话、{} 条历史、{} 个书签（本机 {} 个 AI 凭据）",
                                report.passwords_applied,
                                report.cookies_applied,
                                history_cnt,
                                bookmarks_cnt,
                                oauth_hydrated
                            )
                        } else {
                            format!(
                                "Encrypted vault unlocked & synced: {} password(s), {} session(s), {} history, {} bookmark(s) ({} local AI account(s))",
                                report.passwords_applied,
                                report.cookies_applied,
                                history_cnt,
                                bookmarks_cnt,
                                oauth_hydrated
                            )
                        };
                        shell.emit_local_vault_toast(active_chat_opt, msg.clone(), 3500, cx);
                        shell.append_local_vault_notice(active_chat_opt, "vault_unlocked", msg, cx);
                    }
                    Err(err) => {
                        shell.bot_browser.vault_custody_status_note = Some(err.clone());
                        shell.emit_local_vault_toast(active_chat_opt, err.clone(), 3500, cx);
                        shell.append_local_vault_notice(active_chat_opt, "vault_err", err, cx);
                        shell.sync_vault_custody_to_settings(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn execute_local_vault_sync(
        &mut self,
        user_id: u64,
        active_chat_opt: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id();
        let Some(unlocked_key) = self.bot_browser.unlocked_vault_key.clone() else {
            let msg = if self.bot_browser.vault_locked_needs_passphrase {
                tr_str(
                    lang,
                    "保险库尚未解锁，请在「设置 → 隐私与安全」核对设备批准或输入恢复密钥",
                    "Vault is locked. Approve sync or enter your Emergency Kit in Settings → Privacy & Security.",
                )
            } else {
                tr_str(
                    lang,
                    "尚未启用云端端到端同步，请在「设置 → 隐私与安全」检查保管库状态",
                    "E2EE cloud sync not unlocked yet. Check Vault status in Settings → Privacy & Security.",
                )
            }
            .to_string();
            self.emit_local_vault_toast(active_chat_opt, msg.clone(), 3000, cx);
            self.append_local_vault_notice(active_chat_opt, "vault_sync_locked", msg, cx);
            return;
        };

        let Ok(orch) = self.ensure_bot_browser_orchestrator(cx) else {
            return;
        };
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let since_rev = self.bot_browser.vault_sync_revision;
        let local_browser_sync_ctx = self.build_browser_sync_local_context(user_id, cx);
        let profiles_root = local_browser_sync_ctx.user_browser_dir.join("profiles");
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let sync_res = runtime
                .spawn({
                    let fence = fence.clone();
                    let unlocked_key = Arc::clone(&unlocked_key);
                    let orch = Arc::clone(&orch);
                    async move {
                        let pull_report = pull_and_apply_user_vault_items_with_context(
                            &fence.client,
                            Some((&fence.token, fence.client_epoch)),
                            &unlocked_key,
                            user_id,
                            orch.vault(),
                            &profiles_root,
                            since_rev,
                            Some(&local_browser_sync_ctx),
                        )
                        .await?;
                        // Cloud AI credential sync is disabled: sync passwords & all browser data.
                        let mut rev = pull_report.latest_revision;
                        let push_report = push_all_local_vault_items_with_context(
                            &fence.client,
                            Some((&fence.token, fence.client_epoch)),
                            &unlocked_key,
                            user_id,
                            orch.vault(),
                            &profiles_root,
                            None,
                            &mut rev,
                            Some(&local_browser_sync_ctx),
                            None,
                        )
                        .await?;
                        let pending = fetch_pending_device_sync_rows(&fence).await;
                        let orch_metas = Arc::clone(&orch);
                        let metas = tokio::task::spawn_blocking(move || {
                            collect_credential_metas_from_vault(orch_metas.vault())
                        })
                        .await
                        .unwrap_or_default();
                        Ok::<_, String>((pull_report, push_report, metas, pending))
                    }
                })
                .await
                .map_err(|e| format!("vault sync task error: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                let lang = shell.active_lang_id();
                match sync_res {
                    Ok((pull_r, push_r, metas, pending)) => {
                        shell.bot_browser.vault_sync_revision = push_r.latest_revision;
                        shell.bot_browser.vault_last_sync_at_ms = Some(current_epoch_ms());
                        shell.bot_browser.vault_last_sync_count = metas
                            .len()
                            .max(pull_r.passwords_applied + push_r.passwords_pushed);
                        shell.bot_browser.cached_credential_metas = metas;
                        shell.bot_browser.pending_device_approvals = pending;
                        shell.apply_browser_sync_pull_data_to_ui(pull_r.browser_sync, cx);
                        shell.sync_vault_custody_to_settings(cx);
                        let msg = if lang.starts_with("zh") {
                            format!(
                                "E2EE 双向同步完成：拉取 {} 密码/{} Cookie，上传 {} 密码/{} Cookie (rev {})",
                                pull_r.passwords_applied,
                                pull_r.cookies_applied,
                                push_r.passwords_pushed,
                                push_r.cookies_pushed,
                                push_r.latest_revision
                            )
                        } else {
                            format!(
                                "E2EE vault sync complete: pulled {} pw/{} cookie, pushed {} pw/{} cookie (rev {})",
                                pull_r.passwords_applied,
                                pull_r.cookies_applied,
                                push_r.passwords_pushed,
                                push_r.cookies_pushed,
                                push_r.latest_revision
                            )
                        };
                        shell.emit_local_vault_toast(active_chat_opt, msg.clone(), 3200, cx);
                        shell.append_local_vault_notice(active_chat_opt, "vault_synced", msg, cx);
                    }
                    Err(err) => {
                        shell.emit_local_vault_toast(active_chat_opt, err.clone(), 3200, cx);
                        shell.append_local_vault_notice(active_chat_opt, "vault_err", err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Hydrates discovered local AI subscriptions into `local_fabushi` strictly on this device.
    /// (Cloud vault upload of AI OAuth credentials has been intentionally removed.)
    pub fn sync_discovered_subscriptions_to_local_fabushi_and_vault(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated {
            return;
        }
        let items: Vec<_> = self
            .magpie_local
            .discovered_items
            .iter()
            .filter(|i| self.magpie_local.is_local_item_usable(&i.account.id))
            .cloned()
            .collect();
        if items.is_empty() {
            return;
        }
        let Some(ref host) = self.bot_browser.local_fabushi else {
            return;
        };
        let uid_str = self.session_sync.user_id.map(|u| u.to_string());
        let fp = discovered_subscriptions_fingerprint(&items);
        let already_usable = has_usable_local_fabushi_provider_for_user(host, uid_str.as_deref());
        if already_usable
            && self
                .bot_browser
                .hydrated_subscriptions_fingerprint
                .as_deref()
                == Some(fp.as_str())
        {
            self.sync_local_fabushi_provider_preferences();
            self.sync_active_bot_execution_hud_to_stage(cx);
            return;
        }
        self.bot_browser.hydrated_subscriptions_fingerprint = Some(fp);
        hydrate_local_subscriptions_into_fabushi_for_user(host, &items, uid_str.as_deref());
        crate::views::app_shell::local_subscription_bridge::apply_local_subscription_health_to_fabushi_for_user(
            host,
            &self.magpie_local.discovered_health,
            uid_str.as_deref(),
        );
        self.sync_local_fabushi_provider_preferences();
        self.sync_active_bot_execution_hud_to_stage(cx);
    }

    /// Auto-pushes a newly saved password record (`cred_id`) to `/api/v1/user-vault/items/password/<cred_id>`
    /// when `unlocked_vault_key` is present.
    pub fn push_password_item_to_vault_if_unlocked(
        &mut self,
        credential_id: String,
        cx: &mut Context<Self>,
    ) {
        let (Some(unlocked_key), Some(user_id), Some(orch)) = (
            self.bot_browser.unlocked_vault_key.clone(),
            self.session_sync.user_id,
            self.bot_browser.orchestrator.clone(),
        ) else {
            return;
        };
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let mut known_rev = self.bot_browser.vault_sync_revision;
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let fence_task = fence.clone();
            let res = runtime
                .spawn(async move {
                    let record = orch
                        .vault()
                        .export_for_sync(&credential_id)
                        .map_err(|e| format!("export_for_sync failed: {e}"))?;
                    let bytes = Zeroizing::new(
                        serde_json::to_vec(&record)
                            .map_err(|e| format!("serialize password payload failed: {e}"))?,
                    );
                    let rev = seal_and_put_vault_item_pinned(
                        &fence_task.client,
                        &fence_task.token,
                        fence_task.client_epoch,
                        &unlocked_key,
                        user_id,
                        UserVaultCategory::Password,
                        &credential_id,
                        &bytes,
                        &mut known_rev,
                    )
                    .await?;
                    let orch_metas = Arc::clone(&orch);
                    let metas = tokio::task::spawn_blocking(move || {
                        collect_credential_metas_from_vault(orch_metas.vault())
                    })
                    .await
                    .unwrap_or_default();
                    Ok::<_, String>((rev, metas))
                })
                .await
                .ok()
                .and_then(|r| r.ok());
            if let Some((new_rev, metas)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if fence.is_valid(shell)
                        && shell.bot_browser.vault_bootstrap_generation == boot_gen
                    {
                        shell.bot_browser.vault_sync_revision =
                            shell.bot_browser.vault_sync_revision.max(new_rev);
                        shell.bot_browser.vault_last_sync_at_ms = Some(current_epoch_ms());
                        shell.bot_browser.vault_last_sync_count = metas.len();
                        shell.bot_browser.cached_credential_metas = metas;
                        shell.sync_vault_custody_to_settings(cx);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Auto-packs and pushes built-in browser profile cookies for `session_id` (or all active profiles)
    /// when `unlocked_vault_key` is present.
    pub fn push_browser_cookies_for_session_if_unlocked(
        &mut self,
        session_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (Some(unlocked_key), Some(user_id)) = (
            self.bot_browser.unlocked_vault_key.clone(),
            self.session_sync.user_id,
        ) else {
            return;
        };
        let profiles_root = if let Some(o) = self.bot_browser.orchestrator.as_ref() {
            o.config().data_dir.join("profiles")
        } else {
            self.ensure_fabushi_harness()
                .bot_browser_dir(Some(user_id))
                .join("profiles")
        };
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let mut known_rev = self.bot_browser.vault_sync_revision;
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let fence_task = fence.clone();
            let res = runtime
                .spawn(async move {
                    let dirs = collect_nonempty_profile_dirs(&profiles_root, session_id.as_deref());
                    for (profile_key, dir_path) in dirs {
                        if let Ok(packed) = BrowserProfileSnapshot::pack_storage_dir(
                            &dir_path,
                            None,
                            MAX_PROFILE_BUNDLE_BYTES,
                        ) {
                            let _ = seal_and_put_vault_item_pinned(
                                &fence_task.client,
                                &fence_task.token,
                                fence_task.client_epoch,
                                &unlocked_key,
                                user_id,
                                UserVaultCategory::BrowserCookie,
                                &profile_key,
                                &packed,
                                &mut known_rev,
                            )
                            .await;
                        }
                    }
                    known_rev
                })
                .await
                .ok();
            if let Some(new_rev) = res {
                let _ = weak.update(app, |shell, _| {
                    if fence.is_valid(shell)
                        && shell.bot_browser.vault_bootstrap_generation == boot_gen
                    {
                        shell.bot_browser.vault_sync_revision =
                            shell.bot_browser.vault_sync_revision.max(new_rev);
                    }
                });
            }
        })
        .detach();
    }

    /// Runs a Fabushi Bot turn locally in-process using `local_fabushi` + `BotBrowserOrchestrator`,
    /// displays the reply in `ConversationStage`, archives the non-secret final reply via
    /// `client.archive_local_bot_reply`, and syncs built-in browser cookies E2EE if unlocked.
    pub fn spawn_local_fabushi_turn(
        &mut self,
        chat_id: u64,
        target: LocalFabushiBotTarget,
        explicit_session_id: Option<String>,
        prompt: String,
        cx: &mut Context<Self>,
    ) {
        let inferred_thread = explicit_session_id
            .as_deref()
            .and_then(extract_thread_id_from_local_session_id);
        self.spawn_local_fabushi_turn_with_attachments_in_thread(
            chat_id,
            inferred_thread,
            target,
            explicit_session_id,
            prompt,
            Vec::new(),
            Vec::new(),
            cx,
        );
    }

    /// Thread-scoped variant of [`Self::spawn_local_fabushi_turn`] that strictly isolates
    /// Side Chat (`旁聊`) turns from Main Chat (`None`).
    pub fn spawn_local_fabushi_turn_in_thread(
        &mut self,
        chat_id: u64,
        target_thread_id: Option<String>,
        target: LocalFabushiBotTarget,
        explicit_session_id: Option<String>,
        prompt: String,
        cx: &mut Context<Self>,
    ) {
        self.spawn_local_fabushi_turn_with_attachments_in_thread(
            chat_id,
            target_thread_id,
            target,
            explicit_session_id,
            prompt,
            Vec::new(),
            Vec::new(),
            cx,
        );
    }

    /// Multimodal variant of [`Self::spawn_local_fabushi_turn`] that attaches base64-encoded
    /// images (from pasted screenshots or uploaded photos) directly to the Hermes LLM turn.
    pub fn spawn_local_fabushi_turn_with_images(
        &mut self,
        chat_id: u64,
        target: LocalFabushiBotTarget,
        explicit_session_id: Option<String>,
        prompt: String,
        images: Vec<fabushi_agent::hermes::HermesImageAttachment>,
        cx: &mut Context<Self>,
    ) {
        let inferred_thread = explicit_session_id
            .as_deref()
            .and_then(extract_thread_id_from_local_session_id);
        self.spawn_local_fabushi_turn_with_attachments_in_thread(
            chat_id,
            inferred_thread,
            target,
            explicit_session_id,
            prompt,
            images,
            Vec::new(),
            cx,
        );
    }

    /// Full multimodal + file/voice attachment variant of [`Self::spawn_local_fabushi_turn`].
    pub fn spawn_local_fabushi_turn_with_attachments(
        &mut self,
        chat_id: u64,
        target: LocalFabushiBotTarget,
        explicit_session_id: Option<String>,
        prompt: String,
        images: Vec<fabushi_agent::hermes::HermesImageAttachment>,
        attachments: Vec<LocalTurnAttachment>,
        cx: &mut Context<Self>,
    ) {
        let inferred_thread = explicit_session_id
            .as_deref()
            .and_then(extract_thread_id_from_local_session_id);
        self.spawn_local_fabushi_turn_with_attachments_in_thread(
            chat_id,
            inferred_thread,
            target,
            explicit_session_id,
            prompt,
            images,
            attachments,
            cx,
        );
    }

    /// Thread-scoped full multimodal + file/voice attachment local Fabushi Bot turn runner.
    /// Copies every attached file/audio/voice into the target bot's workspace directory so tools
    /// (`read_file`, `search_files`, `terminal`, `execute_code`, `speech_to_text`) can inspect
    /// them directly within `SecurityEngine` workspace confinement, while strictly isolating
    /// Side Chat (`Some(tid)`) sessions, timelines, and persistence from Main Chat (`None`).
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_local_fabushi_turn_with_attachments_in_thread(
        &mut self,
        chat_id: u64,
        target_thread_id: Option<String>,
        target: LocalFabushiBotTarget,
        explicit_session_id: Option<String>,
        prompt: String,
        images: Vec<fabushi_agent::hermes::HermesImageAttachment>,
        attachments: Vec<LocalTurnAttachment>,
        cx: &mut Context<Self>,
    ) {
        let _ = self.spawn_local_fabushi_turn_with_structured_context(
            chat_id,
            target_thread_id,
            target,
            explicit_session_id,
            prompt,
            images,
            attachments,
            Vec::new(),
            cx,
        );
    }

    /// Multimodal local Fabushi Bot turn runner that additionally appends trust-boundary-fenced
    /// `extra_structured_context_sections` (used by Point and Chat) and returns the allocated `turn_seq`.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_local_fabushi_turn_with_structured_context(
        &mut self,
        chat_id: u64,
        target_thread_id: Option<String>,
        target: LocalFabushiBotTarget,
        explicit_session_id: Option<String>,
        prompt: String,
        images: Vec<fabushi_agent::hermes::HermesImageAttachment>,
        attachments: Vec<LocalTurnAttachment>,
        extra_structured_context_sections: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.spawn_local_fabushi_turn_internal(
            chat_id,
            target_thread_id,
            target,
            explicit_session_id,
            prompt,
            images,
            attachments,
            extra_structured_context_sections,
            None,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_local_fabushi_turn_internal(
        &mut self,
        chat_id: u64,
        target_thread_id: Option<String>,
        target: LocalFabushiBotTarget,
        explicit_session_id: Option<String>,
        prompt: String,
        images: Vec<fabushi_agent::hermes::HermesImageAttachment>,
        attachments: Vec<LocalTurnAttachment>,
        extra_structured_context_sections: Vec<String>,
        resume_activity_topic: Option<(String, String, String)>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let Some(host) = self.bot_browser.local_fabushi.clone() else {
            return None;
        };
        let Some(user_id) = self.session_sync.user_id else {
            return None;
        };
        if self.bot_browser.watch_listener_generation == 0 {
            self.spawn_watch_runtime_listener(Arc::clone(&host), cx);
        }
        self.ensure_local_webmcp_bridge_listener(cx);
        self.sync_local_miniapp_bridge_snapshot(cx);

        let target_thread_id = target_thread_id
            .or_else(|| {
                explicit_session_id
                    .as_deref()
                    .and_then(extract_thread_id_from_local_session_id)
            })
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let is_side_chat_turn = target_thread_id.is_some();
        let turn_key: LocalTurnKey = (chat_id, target_thread_id.clone());

        let is_reactive_wakeup = prompt.trim_start().starts_with("[REACTIVE_WAKEUP]");
        if !is_reactive_wakeup && !is_side_chat_turn {
            self.bot_browser.consecutive_auto_wakeups.insert(chat_id, 0);
        }
        self.bot_browser.local_turn_seq = self.bot_browser.local_turn_seq.wrapping_add(1);
        let turn_seq = self.bot_browser.local_turn_seq;
        self.bot_browser
            .latest_turn_seq_by_chat
            .lock()
            .insert(turn_key.clone(), turn_seq);
        let activity_topic_started_ms = chrono::Utc::now().timestamp_millis();
        let target_bot_id_str = (target.bot_user_id > 0).then(|| target.bot_user_id.to_string());
        let (activity_topic_id, resumed_existing_topic, resumed_wakeup_summary) =
            match resume_activity_topic {
                Some((resumed_bid, resumed_tid, wakeup_sum))
                    if target_bot_id_str.as_deref() == Some(resumed_bid.as_str())
                        && !resumed_tid.trim().is_empty() =>
                {
                    (resumed_tid, true, Some(wakeup_sum))
                }
                _ => (
                    format!("turn:{chat_id}:{activity_topic_started_ms}:{turn_seq}"),
                    false,
                    None,
                ),
            };
        let prev_turn_topic = self
            .bot_browser
            .active_local_turn_topics
            .lock()
            .remove(&turn_key);
        let prev_turn_handle = self
            .bot_browser
            .active_local_turns
            .lock()
            .remove(&turn_key)
            .map(|(_, h)| h);
        let prev_turn_session_id = self
            .bot_browser
            .active_local_turn_sessions
            .lock()
            .remove(&turn_key)
            .map(|(_, sid)| sid);
        if prev_turn_handle.is_some() || prev_turn_session_id.is_some() {
            let sid_to_cancel = prev_turn_session_id.unwrap_or_else(|| match &turn_key.1 {
                Some(tid) => format!("local_chat_{chat_id}_thread_{tid}"),
                None => format!("local_chat_{chat_id}"),
            });
            for (_, engine_cancel) in host.all_engines() {
                let _ = engine_cancel.cancel_session(&sid_to_cancel);
            }
            if let Some(ref prev_handle) = prev_turn_handle {
                prev_handle.abort();
            }
        }
        if let Some((_, prev_bid, prev_tid)) = prev_turn_topic {
            if prev_tid != activity_topic_id {
                self.finalize_activity_topic_if_orphaned(
                    &prev_bid,
                    &prev_tid,
                    BotActivityStatus::Completed,
                    None,
                    cx,
                );
            }
        }
        if let Some(ref bid_str) = target_bot_id_str {
            self.bot_browser.active_local_turn_topics.lock().insert(
                turn_key.clone(),
                (turn_seq, bid_str.clone(), activity_topic_id.clone()),
            );
            if resumed_existing_topic {
                let wake_detail = resumed_wakeup_summary
                    .as_deref()
                    .map(|s| summarize_activity_text(s, 180))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        if self.active_lang_id().starts_with("zh") {
                            "后台监听触发，助手已自动唤醒继续执行".to_string()
                        } else {
                            "Background watch triggered; assistant resumed".to_string()
                        }
                    });
                let is_zh_now = self.active_lang_id().starts_with("zh");
                let store = self.ensure_fabushi_harness().activity_store();
                let _ = store.upsert_topic(UpsertBotActivityTopicInput {
                    topic_id: activity_topic_id.clone(),
                    bot_id: bid_str.clone(),
                    kind: BotActivityKind::Chat,
                    title: String::new(),
                    summary: wake_detail.clone(),
                    status: BotActivityStatus::Running,
                    is_scheduled: false,
                    source_ref: Some(activity_topic_id.clone()),
                    created_at_ms: Some(activity_topic_started_ms),
                    updated_at_ms: Some(activity_topic_started_ms),
                });
                let _ = store.record(RecordBotActivityInput {
                    bot_id: bid_str.clone(),
                    kind: BotActivityKind::Chat,
                    title: if is_zh_now {
                        "后台监听已唤醒".to_string()
                    } else {
                        "Background watch resumed".to_string()
                    },
                    detail: wake_detail,
                    status: BotActivityStatus::Completed,
                    source_ref: Some(activity_topic_id.clone()),
                    topic_id: Some(activity_topic_id.clone()),
                    created_at_ms: Some(activity_topic_started_ms),
                });
                if self
                    .active_fabushi_bot_for_fusion(cx)
                    .is_some_and(|fab| fab.bot_user_id == target.bot_user_id)
                {
                    self.refresh_active_bot_fusion_snapshot(cx);
                }
            }
        }
        // If the user sent a fresh follow-up message (e.g. "继续" after manually opening/logging
        // into a page in the built-in browser), unblock any paused takeover gate so the new turn
        // can inspect the live tab immediately instead of deadlocking behind a stale gate.
        if !is_reactive_wakeup {
            self.bot_browser.pending_takeover_resumes.remove(&turn_key);
            self.unblock_paused_browser_sessions_for_chat(chat_id, false);
        }
        let active_turns_arc = Arc::clone(&self.bot_browser.active_local_turns);
        let active_turn_sessions_arc = Arc::clone(&self.bot_browser.active_local_turn_sessions);
        let active_turn_topics_arc = Arc::clone(&self.bot_browser.active_local_turn_topics);
        let latest_turn_seq_arc = Arc::clone(&self.bot_browser.latest_turn_seq_by_chat);
        let chat_commit_chain = Arc::clone(&self.session_sync.chat_commit_chain);
        let (stage_thread_id, stage_draft_side_chat, stage_is_group) = {
            let st = self.stage.read(cx);
            if st.active_chat_id == Some(chat_id) {
                (
                    st.active_thread_id.clone(),
                    st.draft_side_chat,
                    st.is_effective_group_chat(),
                )
            } else {
                (None, false, false)
            }
        };
        let active_topic_id = self.active_topic_id_for_chat(chat_id);
        let explicit_session_is_side = explicit_session_id.as_deref().is_some_and(|sid| {
            let low = sid.to_ascii_lowercase();
            low.contains("thread") || low.contains("side") || low.starts_with("group:")
        });
        let session_id = explicit_session_id.unwrap_or_else(|| {
            local_fabushi_session_id(chat_id, target.bot_user_id, target_thread_id.as_deref())
        });
        let is_group_room = stage_is_group
            || self
                .session_sync
                .rich_chats_by_id
                .get(&chat_id)
                .is_some_and(|rc| rc.is_group || rc.is_channel)
            || fabushi_agent::fabushi_bot::is_room_session_key(&session_id);
        let is_eligible_main_chat_turn = !is_reactive_wakeup
            && !is_side_chat_turn
            && !explicit_session_is_side
            && stage_thread_id.is_none()
            && !stage_draft_side_chat
            && active_topic_id.is_none()
            && !is_group_room;
        let user_prompt_for_feed = is_eligible_main_chat_turn.then(|| prompt.clone());
        let activity_prompt_raw = prompt.clone();
        self.bot_browser
            .active_browser_sessions
            .insert(session_id.clone(), session_id.clone());

        let lang = self.active_lang_id().to_string();
        let is_zh = lang.starts_with("zh");
        let thinking_txt = tr_str(&lang, "正在思考…", "Thinking…").to_string();
        if !is_side_chat_turn {
            self.sidebar.update(cx, |sb, sb_cx| {
                sb.set_typing(chat_id, Some(thinking_txt.clone()));
                sb.set_bot_execution_state(chat_id, "working");
                sb_cx.notify();
            });
        }
        let viewing_target_thread = self.stage.update(cx, |st, st_cx| {
            if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                st.is_bot_chat = true;
                st.set_live_agent_steps(Vec::new());
                st.set_bot_activity("thinking", Some(thinking_txt.clone()));
                st.start_bot_activity_ticker(st_cx);
                st_cx.notify();
                true
            } else {
                false
            }
        });
        if viewing_target_thread {
            self.composer.update(cx, |c, ccx| {
                c.set_agent_busy(true);
                ccx.notify();
            });
        }

        let Some(fence) = self.capture_client_fence() else {
            {
                let mut guard = self.bot_browser.active_local_turn_topics.lock();
                if guard
                    .get(&turn_key)
                    .is_some_and(|(seq, _, _)| *seq == turn_seq)
                {
                    guard.remove(&turn_key);
                }
            }
            if resumed_existing_topic {
                if let Some(ref bid_str) = target_bot_id_str {
                    self.finalize_activity_topic_if_orphaned(
                        bid_str,
                        &activity_topic_id,
                        BotActivityStatus::Completed,
                        None,
                        cx,
                    );
                }
            }
            return None;
        };
        let client = self.client.clone();
        let runtime = self.client.runtime().clone();
        let bot_user_id = target.bot_user_id;
        let bot_display_name = target.display_name.clone();
        let provision_spec = target.provision_spec.clone();
        let bot_username_resolved = provision_spec
            .as_ref()
            .map(|s| s.username.trim().trim_start_matches('@').to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.miniapps
                    .fabushi_bots
                    .iter()
                    .find(|fb| fb.bot_user_id == bot_user_id)
                    .map(|fb| fb.username.trim().trim_start_matches('@').to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                self.miniapps
                    .bot_profiles_cache
                    .values()
                    .find(|p| p.bot.bot_user_id == bot_user_id)
                    .map(|p| p.bot.username.trim().trim_start_matches('@').to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                self.session_sync
                    .rich_chats_by_id
                    .get(&chat_id)
                    .and_then(|rc| rc.peer_username.as_deref().or(rc.username.as_deref()))
                    .map(|u| u.trim().trim_start_matches('@').to_string())
                    .filter(|s| !s.is_empty())
            });
        let target_is_first_party_bot = bot_user_id
            == fabushi_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID
            || bot_username_resolved.as_deref().is_some_and(|u| {
                u.trim()
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case("fabushi_bot")
            });
        let mut seen_overlay_eids = std::collections::HashSet::new();
        let mut scoped_overlay_entities = Vec::new();
        // 1) All floating MiniApps explicitly dragged into THIS chat (user-authorized for this bot).
        for ov in self.floating_miniapp_entities_for_chat(chat_id) {
            if seen_overlay_eids.insert(ov.entity_id()) {
                scoped_overlay_entities.push(ov);
            }
        }
        // 2) Within THIS chat's OWN right sidebar only (never other chats):
        //    - This bot's own companion MiniApp tab(s), AND
        //    - For the primary first-party assistant (`@fabushi_bot`), any offline `.fapp` tab
        //      currently open in THIS chat's right sidebar.
        if let Some(sp) = self.bot_fusion.side_panel_for_chat(chat_id) {
            for tab in &sp.miniapp_tabs {
                let (w_bot, is_offline_fapp) = {
                    let w = tab.webview.read(cx);
                    (w.bot_username.clone(), w.fapp_offline_mode)
                };
                let eff_bot = if !w_bot.trim().is_empty() {
                    w_bot.trim().trim_start_matches('@')
                } else {
                    tab.bot_username.trim().trim_start_matches('@')
                };
                let matches_companion = bot_username_resolved
                    .as_deref()
                    .is_some_and(|target_un| eff_bot.eq_ignore_ascii_case(target_un));
                if (matches_companion || (target_is_first_party_bot && is_offline_fapp))
                    && seen_overlay_eids.insert(tab.webview.entity_id())
                {
                    scoped_overlay_entities.push(tab.webview.clone());
                }
            }
        }
        // 3) Legacy ModalSheet overlay only if explicitly bound to THIS chat and bot (or offline
        //    `.fapp` for `@fabushi_bot`).
        if let Some(ref ov) = self.miniapps.miniapp_overlay {
            let eligible = {
                let w = ov.read(cx);
                let matches_companion =
                    bot_username_resolved.as_deref().is_some_and(|target_un| {
                        w.bot_username
                            .trim()
                            .trim_start_matches('@')
                            .eq_ignore_ascii_case(target_un)
                    });
                w.presentation_mode
                    == crate::components::bots::bot_attach_web_view::MiniAppPresentationMode::ModalSheet
                    && w.target_chat_i64() == Some(chat_id as i64)
                    && (matches_companion || (target_is_first_party_bot && w.fapp_offline_mode))
            };
            if eligible && seen_overlay_eids.insert(ov.entity_id()) {
                scoped_overlay_entities.push(ov.clone());
            }
        }
        let mut active_overlays_owned = Vec::new();
        for ov in scoped_overlay_entities {
            let w = ov.read(cx);
            let bot_un = w.bot_username.trim().trim_start_matches('@').to_string();
            let short = w.current_short_name();
            if bot_un.is_empty() && short.trim().is_empty() && w.active_fapp_id.is_none() {
                continue;
            }
            let app_id = w
                .active_fapp_id
                .clone()
                .or_else(|| w.paired_fapp_app_id.clone())
                .or_else(|| w.app_id.clone());
            active_overlays_owned.push((
                bot_un,
                short,
                app_id,
                w.fapp_offline_mode,
                w.last_webmcp_state_summary.clone(),
                w.webmcp_discovered_tools.clone(),
                w.webmcp_discovered_resources.clone(),
            ));
        }
        let active_overlays_snap: Vec<ActiveOverlayMiniAppSnapshot<'_>> = active_overlays_owned
            .iter()
            .map(
                |(bot_un, short, app_id, fapp_offline_mode, state_snap, tools, resources)| {
                    ActiveOverlayMiniAppSnapshot {
                        bot_username: bot_un.as_str(),
                        short_name: short.as_str(),
                        app_id: app_id.as_deref(),
                        fapp_offline_mode: *fapp_offline_mode,
                        live_state_summary: state_snap.as_ref(),
                        discovered_tools: tools.as_slice(),
                        discovered_resources: resources.as_slice(),
                    }
                },
            )
            .collect();
        let bound_miniapps = build_bound_miniapp_contexts_for_bot(
            bot_user_id,
            bot_username_resolved.as_deref(),
            &self.miniapps.catalog_miniapps,
            &self.miniapps.installed_miniapps,
            &self.miniapps.recent_mini_apps,
            &self.miniapps.live_state_summaries,
            &active_overlays_snap,
        );
        let miniapp_titles_by_short: HashMap<String, String> = bound_miniapps
            .iter()
            .map(|app| (app.short_name.to_ascii_lowercase(), app.title.clone()))
            .collect();
        let explicit_profile_model = self
            .computers
            .bot_profiles
            .get(&(bot_user_id.max(0) as u64))
            .map(|p| p.preferred_model.trim().to_string())
            .filter(|m| {
                !m.is_empty()
                    && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(m)
            });
        let session_id_for_run = session_id.clone();

        fn tool_name_to_trace_icon(tool_name: &str) -> TraceSpanIcon {
            let lower = tool_name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "terminal" | "shell_exec" | "computer_exec" | "process_exec" | "execute_code"
            ) {
                TraceSpanIcon::Command
            } else if matches!(
                lower.as_str(),
                "search_files" | "grep" | "glob" | "web_search" | "memory_search"
            ) {
                TraceSpanIcon::Search
            } else if matches!(
                lower.as_str(),
                "read_file" | "list_directory" | "view_file" | "file_read" | "todo_read"
            ) {
                TraceSpanIcon::Read
            } else if matches!(
                lower.as_str(),
                "write_file"
                    | "patch"
                    | "edit_file"
                    | "file_write"
                    | "apply_patch"
                    | "todo_write"
                    | "plan_create"
            ) {
                TraceSpanIcon::Edit
            } else if lower.starts_with("browser_")
                || lower.starts_with("miniapp__")
                || lower.starts_with("webmcp_")
                || matches!(lower.as_str(), "web_extract" | "http_request" | "fetch")
            {
                TraceSpanIcon::Web
            } else {
                TraceSpanIcon::Tool
            }
        }

        fn truncate_preview(text: &str, max_chars: usize) -> String {
            let line = text
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or(text.trim());
            let mut out: String = line.chars().take(max_chars).collect();
            if line.chars().count() > max_chars {
                out.push('…');
            }
            out
        }

        fn truncate_stderr_snippet(raw: &str) -> String {
            let trimmed = raw.trim();
            let mut out: String = trimmed.chars().take(600).collect();
            if trimmed.chars().count() > 600 {
                out.push('…');
            }
            out
        }

        let floating_tabs_base = self.collect_chat_floating_tabs_context(chat_id, cx);
        let floating_live_backends = self.collect_chat_floating_tab_live_backends(chat_id, cx);

        let (ev_tx, mut ev_rx) =
            tokio::sync::mpsc::unbounded_channel::<Result<HermesEvent, String>>();

        // Spawn Hermes streaming engine on the Tokio runtime and forward every live event.
        {
            let runtime_bg = runtime.clone();
            let bot_display_name_bg = bot_display_name.clone();
            let ev_tx_bg = ev_tx.clone();
            let active_turns_bg = Arc::clone(&active_turns_arc);
            let active_turn_sessions_bg = Arc::clone(&active_turn_sessions_arc);
            let prev_turn_handle_bg = prev_turn_handle;
            let fence_for_bundle = fence.clone();
            let live_state_summaries_bg = self.miniapps.live_state_summaries.clone();
            let (default_bot_avatar_shape, default_bot_avatar_color) =
                if bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID {
                    let sb = self.sidebar.read(cx);
                    match self.resolve_bot_avatar_spec(
                        chat_id,
                        Some(OFFICIAL_DEFAULT_BOT_USER_ID as u64),
                        &sb,
                    ) {
                        Some((_, shape, color)) => (
                            (!shape.trim().is_empty()).then_some(shape),
                            (!color.trim().is_empty()).then_some(color),
                        ),
                        None => (None, None),
                    }
                } else {
                    (None, None)
                };
            let harness_bg = self.ensure_fabushi_harness();
            let feed_service_bg = Arc::clone(harness_bg.feed_service());
            let proactive_service_bg = Arc::clone(harness_bg.proactive_service());
            let moment_cb_bg = self.build_bot_moment_published_callback(feed_service_bg);
            let bot_runtime_policy_bg = self.resolve_effective_bot_runtime_policy(bot_user_id);
            let turn_key_bg = turn_key.clone();
            let proactive_fg_bot_key = (!is_reactive_wakeup).then(|| bot_user_id.to_string());
            struct ProactiveForegroundChatGuard {
                service: Arc<fabushi_harness::FabushiProactiveService>,
                bot_key: String,
            }
            impl Drop for ProactiveForegroundChatGuard {
                fn drop(&mut self) {
                    self.service.set_foreground_chat_active(&self.bot_key, false);
                }
            }
            let proactive_fg_guard = proactive_fg_bot_key.map(|bot_key| {
                proactive_service_bg.set_foreground_chat_active(&bot_key, true);
                ProactiveForegroundChatGuard {
                    service: proactive_service_bg,
                    bot_key,
                }
            });
            runtime_bg.spawn(async move {
                let _proactive_fg_guard = proactive_fg_guard;
                let uid_str = user_id.to_string();
                let core = host.core_engine();
                if !has_usable_local_fabushi_provider_for_user(&host, Some(&uid_str))
                    && has_usable_local_fabushi_provider_for_user(&host, None)
                {
                    core.providers_for_user(&uid_str)
                        .sync_from_router(core.providers());
                    core.persist_user_providers_state(&uid_str);
                    host.sync_all_providers();
                }

                // Fetch and cache read-only public runtime bundle for non-owned public bots
                // (or any bot lacking local persona/skills metadata), non-fatal on offline/404.
                let mut provision_spec_mut = provision_spec;
                let mut bound_miniapps_mut = bound_miniapps;
                let is_non_owned_or_public = bot_user_id != OFFICIAL_DEFAULT_BOT_USER_ID
                    && provision_spec_mut
                        .as_ref()
                        .is_none_or(|s| s.owner_user_id != user_id as i64 || s.description.trim().is_empty());
                let fetched_bundle = if is_non_owned_or_public && bot_user_id > 0 {
                    if let Some(cached) = cached_public_bot_runtime_bundle(user_id, bot_user_id) {
                        Some(cached)
                    } else if let Ok(Ok(bundle)) = tokio::time::timeout(
                        Duration::from_millis(2_500),
                        fence_for_bundle
                            .client
                            .get_fabushi_bot_public_runtime_bundle_with_token(
                                &fence_for_bundle.token,
                                fence_for_bundle.client_epoch,
                                bot_user_id as u64,
                            ),
                    )
                    .await
                    {
                        store_public_bot_runtime_bundle(user_id, bot_user_id, bundle.clone());
                        Some(bundle)
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(ref bundle) = fetched_bundle {
                    let bundle_desc = bundle
                        .system_prompt
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(bundle.description.trim())
                        .to_string();
                    match provision_spec_mut {
                        Some(ref mut spec) => {
                            if spec.description.trim().is_empty() && !bundle_desc.is_empty() {
                                spec.description = bundle_desc;
                            }
                            if spec.title.trim().is_empty() && !bundle.title.trim().is_empty() {
                                spec.title = bundle.title.clone();
                            }
                            if spec.agent_id.is_none() && !bundle.agent_id.trim().is_empty() {
                                spec.agent_id = Some(bundle.agent_id.clone());
                            }
                            if spec.preferred_model.is_none()
                                && !bundle.preferred_model.trim().is_empty()
                                && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(
                                    &bundle.preferred_model,
                                )
                            {
                                spec.preferred_model = Some(bundle.preferred_model.clone());
                            }
                            if spec.thinking_level.is_none()
                                && !bundle.thinking_level.trim().is_empty()
                            {
                                spec.thinking_level = Some(bundle.thinking_level.clone());
                            }
                            if spec.toolset_preset.is_none()
                                && !bundle.toolset_preset.trim().is_empty()
                            {
                                spec.toolset_preset = Some(bundle.toolset_preset.clone());
                            }
                            if spec.commands.is_empty() && !bundle.commands.is_empty() {
                                spec.commands = bundle.commands.clone();
                            }
                        }
                        None => {
                            provision_spec_mut = Some(FabushiBotProvisionSpec {
                                bot_user_id: bundle.bot_user_id,
                                owner_user_id: bundle.owner_user_id,
                                username: bundle.username.clone(),
                                display_name: bundle.display_name.clone(),
                                description: bundle_desc,
                                title: bundle.title.clone(),
                                agent_id: (!bundle.agent_id.trim().is_empty())
                                    .then(|| bundle.agent_id.clone()),
                                avatar_shape: (!bundle.avatar_shape.trim().is_empty())
                                    .then(|| bundle.avatar_shape.clone()),
                                avatar_color: (!bundle.avatar_color.trim().is_empty())
                                    .then(|| bundle.avatar_color.clone()),
                                preferred_model: (!bundle.preferred_model.trim().is_empty()
                                    && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(
                                        &bundle.preferred_model,
                                    ))
                                .then(|| bundle.preferred_model.clone()),
                                thinking_level: (!bundle.thinking_level.trim().is_empty())
                                    .then(|| bundle.thinking_level.clone()),
                                approval_mode: (!bundle.approval_mode.trim().is_empty())
                                    .then(|| bundle.approval_mode.clone()),
                                toolset_preset: (!bundle.toolset_preset.trim().is_empty())
                                    .then(|| bundle.toolset_preset.clone()),
                                commands: bundle.commands.clone(),
                                inline_mode_enabled: bundle.inline_mode_enabled,
                            });
                        }
                    }
                    if bound_miniapps_mut.is_empty() && !bundle.companion_apps.is_empty() {
                        bound_miniapps_mut = build_bound_miniapp_contexts_for_bot(
                            bot_user_id,
                            (!bundle.username.trim().is_empty())
                                .then_some(bundle.username.as_str()),
                            &bundle.companion_apps,
                            &[],
                            &[],
                            &live_state_summaries_bg,
                            &[],
                        );
                    }
                }

                let bot_preferred_model = provision_spec_mut
                    .as_ref()
                    .and_then(|s| s.preferred_model.clone())
                    .or(explicit_profile_model)
                    .map(|m| m.trim().to_string())
                    .filter(|m| {
                        !m.is_empty()
                            && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(
                                m,
                            )
                    });
                let engine = if bot_user_id != OFFICIAL_DEFAULT_BOT_USER_ID {
                    if let Some(spec) = provision_spec_mut {
                        host.provision_or_sync_bot(spec)
                            .map(|i| i.hermes())
                            .unwrap_or_else(|_| host.engine_for_bot(Some(bot_user_id)))
                    } else {
                        host.engine_for_bot(Some(bot_user_id))
                    }
                } else {
                    let display_name = provision_spec_mut
                        .as_ref()
                        .map(|s| s.display_name.trim())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            provision_spec_mut
                                .as_ref()
                                .map(|s| s.username.trim())
                                .filter(|s| !s.is_empty())
                        })
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            let trimmed = bot_display_name_bg.trim();
                            if !trimmed.is_empty() {
                                trimmed.to_string()
                            } else {
                                "Fabushi AI".to_string()
                            }
                        });
                    let mut identity = fabushi_harness::feed::MomentActorIdentity::bot(
                        OFFICIAL_DEFAULT_BOT_USER_ID,
                        display_name,
                    );
                    identity.avatar_shape = provision_spec_mut
                        .as_ref()
                        .and_then(|s| s.avatar_shape.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or(default_bot_avatar_shape);
                    identity.avatar_color = provision_spec_mut
                        .as_ref()
                        .and_then(|s| s.avatar_color.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or(default_bot_avatar_color);
                    identity.avatar_url = core
                        .bot_moment_identity()
                        .filter(|id| id.bot_id == Some(OFFICIAL_DEFAULT_BOT_USER_ID))
                        .and_then(|id| id.avatar_url);
                    core.set_bot_moment_identity(identity);
                    core
                };
                engine.set_moment_published_callback(Some(moment_cb_bg));
                if let Ok(mut sec) = engine.security().write() {
                    let base_ws = engine.config().workspace_root.clone();
                    sec.apply_bot_runtime_policy(&base_ws, &bot_runtime_policy_bg, false);
                }

                let (bundle_prompt_override, mut bundle_structured_sections) =
                    if let Some(ref bundle) = fetched_bundle {
                        sync_public_bot_bundle_into_engine(&engine, bundle)
                    } else {
                        (None, Vec::new())
                    };
                for sec in extra_structured_context_sections {
                    if !sec.trim().is_empty() {
                        bundle_structured_sections.push(sec);
                    }
                }

                let mut floating_combined = floating_tabs_base.unwrap_or_default();
                for (win_id, title, backend) in floating_live_backends {
                    if let Some(snap) =
                        crate::views::app_shell::shell_floating_tabs::capture_live_backend_text_snapshot(
                            backend,
                        )
                        .await
                    {
                        if !floating_combined.is_empty() {
                            floating_combined.push_str("\n\n");
                        }
                        floating_combined.push_str(&format!(
                            "### Live Snapshot ({title}, window_id={win_id})\n{snap}"
                        ));
                    }
                }
                let floating_fenced =
                    crate::views::app_shell::shell_floating_tabs::fence_chat_floating_tabs_context(
                        chat_id,
                        &floating_combined,
                    );

                let base_sp = bot_runtime_policy_bg
                    .persona_override
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| bundle_prompt_override.as_deref())
                    .unwrap_or("");
                let (mut system_prompt, profile_delta) =
                    host.build_turn_system_prompt(bot_user_id, chat_id as i64, base_sp, &[], &[]);
                let local_host_node_id = resolve_local_host_computer_node_id(
                    Some(user_id),
                    &fence_for_bundle.client.device_id(),
                );
                let local_host_ctx = build_local_desktop_host_context_section(
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                    &local_host_node_id,
                );
                if !system_prompt.trim().is_empty() {
                    system_prompt.push_str("\n\n");
                }
                system_prompt.push_str(&local_host_ctx);
                if let Some(fenced_tabs) = floating_fenced {
                    if !system_prompt.trim().is_empty() {
                        system_prompt.push_str("\n\n");
                    }
                    system_prompt.push_str(&fenced_tabs);
                }
                let staged_attachments = stage_local_attachments_for_workspace(
                    &engine.config().workspace_root,
                    chat_id,
                    turn_seq,
                    &attachments,
                );
                let prompt_with_files =
                    format_prompt_with_staged_attachments(&prompt, &staged_attachments, is_zh);
                let effective_prompt = match profile_delta {
                    Some(prefix) => format!("{prefix}\n\n{prompt_with_files}"),
                    None => prompt_with_files,
                };

                if latest_turn_seq_arc.lock().get(&turn_key_bg).copied() != Some(turn_seq) {
                    return;
                }
                let racing_prev_handle = {
                    let mut guard = active_turns_bg.lock();
                    guard.remove(&turn_key_bg).map(|(_, h)| h)
                };
                if prev_turn_handle_bg.is_some() || racing_prev_handle.is_some() {
                    let _ = engine.cancel_session(&session_id_for_run);
                }
                if let Some(prev) = prev_turn_handle_bg {
                    prev.abort();
                    let _ = tokio::time::timeout(Duration::from_millis(400), prev).await;
                }
                if let Some(prev) = racing_prev_handle {
                    prev.abort();
                    let _ = tokio::time::timeout(Duration::from_millis(250), prev).await;
                }

                let session_id_for_tracking = session_id_for_run.clone();
                let mut req = HermesTurnRequest::new(effective_prompt)
                    .with_chat_bot(chat_id as i64, bot_user_id.to_string())
                    .with_bot_name(bot_display_name_bg)
                    .with_session(session_id_for_run)
                    .with_images(images);
                req.user_id = Some(user_id.to_string());
                req.source = "desktop_local_fabushi".to_string();
                req.preset = Some(ToolsetPreset::Full);
                req.bound_miniapps = bound_miniapps_mut;
                req.structured_context_sections = bundle_structured_sections;
                req.backup_models = bot_runtime_policy_bg.backup_models.clone();
                req.backup_models_auto = Some(bot_runtime_policy_bg.backup_models_auto);
                req.bot_runtime_policy = Some(bot_runtime_policy_bg.clone());
                if let Some(model_override) = bot_preferred_model {
                    req.model = Some(model_override);
                }
                if !system_prompt.trim().is_empty() {
                    req.system_prompt = Some(system_prompt);
                }

                match engine.start_turn_stream_with_handle(req) {
                    Ok((mut rx, handle)) => {
                        {
                            let mut guard = active_turns_bg.lock();
                            if latest_turn_seq_arc.lock().get(&turn_key_bg).copied()
                                != Some(turn_seq)
                            {
                                let _ = engine.cancel_session(&session_id_for_tracking);
                                handle.abort();
                                return;
                            }
                            if let Some((_, prev)) =
                                guard.insert(turn_key_bg.clone(), (turn_seq, handle))
                            {
                                prev.abort();
                            }
                            active_turn_sessions_bg.lock().insert(
                                turn_key_bg.clone(),
                                (turn_seq, session_id_for_tracking.clone()),
                            );
                        }
                        while let Some(ev) = rx.recv().await {
                            if ev_tx_bg.send(Ok(ev)).is_err() {
                                break;
                            }
                        }
                        {
                            let mut guard = active_turns_bg.lock();
                            if guard
                                .get(&turn_key_bg)
                                .is_some_and(|(seq, _)| *seq == turn_seq)
                            {
                                guard.remove(&turn_key_bg);
                            }
                        }
                        {
                            let mut sguard = active_turn_sessions_bg.lock();
                            if sguard
                                .get(&turn_key_bg)
                                .is_some_and(|(seq, _)| *seq == turn_seq)
                            {
                                sguard.remove(&turn_key_bg);
                            }
                        }
                    }
                    Err(err) => {
                        let _ = ev_tx_bg.send(Err(err.to_string()));
                    }
                }
            });
        }
        drop(ev_tx);

        let latest_turn_seq_ui = Arc::clone(&self.bot_browser.latest_turn_seq_by_chat);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let is_current_turn = || {
                latest_turn_seq_ui.lock().get(&turn_key).copied() == Some(turn_seq)
            };
            if !is_current_turn() {
                return;
            }

            let turn_started = std::time::Instant::now();
            let stream_flush_interval = Duration::from_millis(80);
            let mut last_stream_flush = turn_started - stream_flush_interval;

            let bot_name_ui = bot_display_name.clone();
            let bot_initials = {
                let i = derive_initials(&bot_name_ui);
                if i.is_empty() {
                    "FA".to_string()
                } else {
                    i
                }
            };
            let bot_color = peer_avatar_color(bot_user_id.max(1) as u64);
            let sender_uid = bot_user_id.max(0) as u64;

            let mut live_steps: Vec<AgentStepEntry> = Vec::new();
            let mut trace_spans: Vec<TraceSpanItem> = Vec::new();
            let mut span_seq = 0usize;

            // Open thinking span state
            let mut thought_buf = String::new();
            let mut open_thought_span_idx: Option<usize> = None;
            let mut open_thought_step_idx: Option<usize> = None;
            let mut last_thought_heading = String::new();

            // Open tool spans keyed by tool_call_id -> (step_idx, trace_span_idx, start_ms)
            let mut open_tools: HashMap<String, (usize, usize, u64)> = HashMap::new();

            // Streaming bubbles state
            let mut commentary_nonces: HashMap<String, (u64, u64, String)> = HashMap::new(); // item_id -> (nonce, start_ms, last_text)
            let mut last_commentary_nonce: Option<u64> = None;
            let mut last_commentary_text: Option<String> = None;
            let mut active_text_stream_nonce: Option<u64> = None;
            let mut active_text_stream_start_ms: Option<u64> = None;
            let mut active_text_accumulated = String::new();
            let mut turn_id_for_plan = format!("turn-{}", client.next_client_nonce());
            let mut active_plan_card_id: Option<u64> = None;
            let mut turn_finished = false;
            let mut turn_entered_sleep = false;
            let mut sleep_watch_id: Option<String> = None;
            let mut sleep_status_detail: Option<String> = None;
            let mut activity_topic_title = if resumed_existing_topic {
                String::new()
            } else {
                derive_topic_title_from_prompt(&activity_prompt_raw, is_zh)
            };
            let activity_prompt_preview = summarize_activity_text(&activity_prompt_raw, 120);
            let mut activity_topic_created = resumed_existing_topic;
            let mut activity_steps_recorded = 0usize;

            // Tracks local_nonce -> server_id as background archives complete so late trace
            // attachments always resolve to the authoritative message ID.
            let remapped_nonces: Arc<parking_lot::Mutex<HashMap<u64, u64>>> =
                Arc::new(parking_lot::Mutex::new(HashMap::new()));

            let spawn_archive_bubble = |nonce: u64,
                                        text: String,
                                        mut commit_ticket: super::shell_state::ChatCommitTicket,
                                        weak_arc: WeakEntity<Self>,
                                        app_cx: &AsyncApp,
                                        fence_arc: ClientCallFence,
                                        rt: Arc<tokio::runtime::Runtime>,
                                        remapped_map: Arc<parking_lot::Mutex<HashMap<u64, u64>>>| {
                let created_at_ms = chrono::Utc::now().timestamp_millis();
                // Persist durably in SQLite BEFORE firing the HTTP POST so an immediate update
                // relaunch, quit, or offline blip never drops this local bot reply from the UI.
                if chat_id > 0 && nonce > 0 && bot_user_id > 0 && !text.trim().is_empty() {
                    fence_arc
                        .client
                        .local_store
                        .upsert_pending_local_bot_archive(
                            fabushi_client::cache::PersistedPendingBotArchive {
                                chat_id,
                                client_nonce: nonce,
                                bot_user_id,
                                sender_name: bot_name_ui.clone(),
                                text: text.clone(),
                                anchor_remote_msg_id: 0,
                                created_at_ms,
                            },
                        );
                }
                app_cx
                    .spawn(async move |app_bg| {
                        if !fence_arc.preflight_ui(&weak_arc, app_bg).await {
                            drop(commit_ticket);
                            return;
                        }
                        let text_for_cache = text.clone();
                        let req = ArchiveLocalBotReplyRequest {
                            bot_user_id,
                            text,
                            reply_to_msg_id: None,
                            client_nonce: Some(nonce),
                            ..Default::default()
                        };
                        let archive_join = rt
                            .spawn({
                                let fence_net = fence_arc.clone();
                                async move {
                                    commit_ticket.wait_turn().await;
                                    let mut last_res = fence_net
                                        .client
                                        .archive_local_bot_reply_with_token(
                                            &fence_net.token,
                                            fence_net.client_epoch,
                                            chat_id as i64,
                                            &req,
                                        )
                                        .await;
                                    for delay_ms in [500u64, 1500u64] {
                                        let retryable = matches!(
                                            &last_res,
                                            Err(fabushi_client::HttpClientError::Network(_))
                                                | Err(fabushi_client::HttpClientError::Proxy(_))
                                                | Err(fabushi_client::HttpClientError::Api {
                                                    status: 429 | 500..=599,
                                                    ..
                                                })
                                        );
                                        if !retryable {
                                            break;
                                        }
                                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                                        last_res = fence_net
                                            .client
                                            .archive_local_bot_reply_with_token(
                                                &fence_net.token,
                                                fence_net.client_epoch,
                                                chat_id as i64,
                                                &req,
                                            )
                                            .await;
                                    }
                                    drop(commit_ticket);
                                    last_res
                                }
                            })
                            .await;
                        let Ok(archive_res) = archive_join else {
                            return;
                        };
                        match archive_res {
                            Ok(archived) => {
                                let server_id = u64::try_from(archived.message_id).unwrap_or(0);
                                let pts = archived.pts;
                                if server_id > 0 {
                                    remapped_map.lock().insert(nonce, server_id);
                                }
                                let _ = weak_arc.update(app_bg, |shell, cx| {
                                    if !fence_arc.is_valid(shell) {
                                        return;
                                    }
                                    if pts > 0 {
                                        shell
                                            .client
                                            .sync_coordinator
                                            .set_pts(ChatId(chat_id as i64), pts);
                                    }
                                    if server_id > 0 {
                                        let is_latest = shell.stage.update(cx, |st, st_cx| {
                                            let mut changed = false;
                                            let mut remapped = false;
                                            if st.is_viewing_main_chat(chat_id)
                                                && reconcile_stage_message_list(
                                                    &mut st.messages,
                                                    nonce,
                                                    server_id,
                                                    DeliveryStatus::Read,
                                                )
                                            {
                                                st.remap_message_id(nonce, server_id);
                                                st.row_height_cache.rebuild_prefix_sums(&st.messages);
                                                changed = true;
                                                remapped = true;
                                            }
                                            if let Some(hist) = st.chat_histories.get_mut(&chat_id) {
                                                if reconcile_stage_message_list(
                                                    hist,
                                                    nonce,
                                                    server_id,
                                                    DeliveryStatus::Read,
                                                ) && !remapped
                                                {
                                                    st.remap_message_id(nonce, server_id);
                                                }
                                            }
                                            st.pending_local_bot_nonces.remove(&nonce);
                                            let latest =
                                                st.is_latest_message_in_chat(chat_id, server_id);
                                            if changed {
                                                st_cx.notify();
                                            }
                                            latest
                                        });
                                        let now_ms = if archived.date_ms > 0 {
                                            archived.date_ms
                                        } else {
                                            created_at_ms
                                        };
                                        shell
                                            .client
                                            .local_store
                                            .remap_local_message_anchor(chat_id, nonce, server_id);
                                        shell.client.local_store.upsert_cached_historical_message(
                                            chat_id,
                                            fabushi_client::HistoricalMessage {
                                                message_id: server_id,
                                                sender_id: sender_uid,
                                                text: text_for_cache.clone(),
                                                content: None,
                                                date: Some(now_ms),
                                                reply_to: None,
                                                is_outgoing: Some(false),
                                                reply_to_info: None,
                                                reactions: Vec::new(),
                                                ttl_seconds: None,
                                                expires_at_ms: None,
                                                send_as_peer_id: None,
                                                reactions_authoritative: false,
                                                ..Default::default()
                                            },
                                        );
                                        if is_latest {
                                            shell.client.local_store.update_cached_dialog_preview(
                                                chat_id,
                                                super::shell_pts_updates::format_sidebar_preview(
                                                    &text_for_cache,
                                                ),
                                                now_ms,
                                                None,
                                            );
                                        }
                                    } else {
                                        shell.stage.update(cx, |st, _| {
                                            st.pending_local_bot_nonces.remove(&nonce);
                                        });
                                    }
                                    shell
                                        .client
                                        .local_store
                                        .delete_pending_local_bot_archive(chat_id, nonce);
                                    cx.notify();
                                });
                            }
                            Err(fabushi_client::HttpClientError::Api {
                                status: 400 | 403 | 404 | 422,
                                ..
                            }) => {
                                let _ = weak_arc.update(app_bg, |shell, cx| {
                                    if !fence_arc.is_valid(shell) {
                                        return;
                                    }
                                    shell.stage.update(cx, |st, _| {
                                        st.pending_local_bot_nonces.remove(&nonce);
                                    });
                                    shell
                                        .client
                                        .local_store
                                        .delete_pending_local_bot_archive(chat_id, nonce);
                                });
                            }
                            Err(_) => {
                                // Retain in `pending_local_bot_archives` so reconnect or next
                                // startup replays this archive idempotently by `client_nonce`.
                            }
                        }
                    })
                    .detach();
            };

            let close_open_thought = |now_ms: u64,
                                      open_thought_span_idx: &mut Option<usize>,
                                      open_thought_step_idx: &mut Option<usize>,
                                      trace_spans: &mut Vec<TraceSpanItem>,
                                      live_steps: &mut Vec<AgentStepEntry>| {
                if let Some(sp_idx) = open_thought_span_idx.take() {
                    if let Some(sp) = trace_spans.get_mut(sp_idx) {
                        sp.end_ms = now_ms.max(sp.start_ms.saturating_add(10));
                        let dur = sp.duration_ms();
                        if let Some(st_idx) = open_thought_step_idx.take() {
                            if let Some(step) = live_steps.get_mut(st_idx) {
                                step.duration_ms = Some(dur);
                            }
                        }
                    } else {
                        *open_thought_step_idx = None;
                    }
                } else {
                    *open_thought_step_idx = None;
                }
            };

            while let Some(item) = ev_rx.recv().await {
                if !is_current_turn() {
                    break;
                }
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                if !is_current_turn() {
                    break;
                }
                let now_ms = turn_started.elapsed().as_millis() as u64;
                match item {
                    Ok(HermesEvent::Meta { turn_id, .. }) => {
                        if !turn_id.trim().is_empty() {
                            turn_id_for_plan = turn_id;
                        }
                    }
                    Ok(HermesEvent::ContextUsageUpdated { state }) => {
                        let vm = crate::views::openbot::ContextUsageViewModel::from_session_state(&state);
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            let is_active = shell.stage.update(cx, |st, st_cx| {
                                if !is_side_chat_turn {
                                    st.context_usage_by_chat.insert(chat_id, vm.clone());
                                }
                                if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                                    st.context_usage = Some(vm.clone());
                                    st_cx.notify();
                                    true
                                } else {
                                    false
                                }
                            });
                            if is_active {
                                let pop_open = shell.stage.read(cx).context_popover_open;
                                shell.composer.update(cx, |c, ccx| {
                                    c.set_context_usage(Some(vm.clone()), pop_open);
                                    if vm.compacting
                                        || vm.compaction_status
                                            == Some(
                                                fabushi_agent::ContextCompactionStatus::Completed,
                                            )
                                    {
                                        c.start_compaction_animation(ccx);
                                    }
                                    ccx.notify();
                                });
                            }
                        });
                    }
                    Ok(HermesEvent::ContextCompaction { compaction, .. }) => {
                        let marker =
                            crate::views::openbot::ContextCompactionMarkerModel::from_snapshot(
                                &compaction,
                            );
                        let ts = format_authoritative_timestamp(Some(
                            chrono::Utc::now().timestamp_millis(),
                        ));
                        let is_running = compaction.status
                            == fabushi_agent::ContextCompactionStatus::Running;
                        let is_done = compaction.status
                            == fabushi_agent::ContextCompactionStatus::Completed;
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            let (updated_vm, marker_local_id) = shell.stage.update(cx, |st, st_cx| {
                                let viewing = st
                                    .is_viewing_thread(chat_id, target_thread_id.as_deref());
                                if !is_side_chat_turn {
                                    let saved_active = st.context_usage.clone();
                                    st.apply_compaction_snapshot_for_chat(chat_id, &compaction);
                                    if !viewing {
                                        st.context_usage = saved_active;
                                    }
                                } else if viewing {
                                    if let Some(ref mut u) = st.context_usage {
                                        u.apply_compaction_snapshot(&compaction);
                                    }
                                }
                                let mid = st.upsert_context_compaction_marker_in_thread(
                                    chat_id,
                                    target_thread_id.as_deref(),
                                    marker.clone(),
                                    &ts,
                                );
                                if is_running && viewing {
                                    st.start_compaction_ticker(st_cx);
                                }
                                let vm = if viewing {
                                    st_cx.notify();
                                    st.context_usage.clone()
                                } else {
                                    None
                                };
                                (vm, mid)
                            });
                            if !is_running {
                                if let Some(ref tid) = target_thread_id {
                                    shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                                } else {
                                    shell.persist_local_chat_message_from_stage(
                                        chat_id,
                                        marker_local_id,
                                        cx,
                                    );
                                }
                            }
                            if let Some(vm) = updated_vm {
                                let pop_open = shell.stage.read(cx).context_popover_open;
                                shell.composer.update(cx, |c, ccx| {
                                    c.set_context_usage(Some(vm), pop_open);
                                    if is_running || is_done {
                                        c.start_compaction_animation(ccx);
                                    }
                                    ccx.notify();
                                });
                            }
                        });
                    }
                    Ok(HermesEvent::ThinkingDelta { text }) => {
                        thought_buf.push_str(&text);
                        let latest_section = thought_buf
                            .rsplit("\n\n")
                            .map(str::trim)
                            .find(|s| !s.is_empty())
                            .unwrap_or("");
                        let heading = extract_thought_title(latest_section);
                        let effective_label = if !heading.is_empty() {
                            heading.clone()
                        } else if is_zh {
                            "思考".to_string()
                        } else {
                            "Thinking".to_string()
                        };

                        let started_new_section = open_thought_span_idx.is_none()
                            || (!heading.is_empty()
                                && !last_thought_heading.is_empty()
                                && heading != last_thought_heading);

                        if started_new_section {
                            close_open_thought(
                                now_ms,
                                &mut open_thought_span_idx,
                                &mut open_thought_step_idx,
                                &mut trace_spans,
                                &mut live_steps,
                            );
                            span_seq += 1;
                            let sp_id = format!("thought-{span_seq}");
                            let sp_idx = trace_spans.len();
                            trace_spans.push(TraceSpanItem {
                                id: sp_id.clone(),
                                parent_id: None,
                                depth: 0,
                                kind: TraceSpanKind::Model,
                                icon: TraceSpanIcon::Thinking,
                                label: effective_label.clone(),
                                detail: None,
                                start_ms: now_ms,
                                end_ms: now_ms,
                                hue_band: TraceSpanKind::Model.default_hue_band()
                                    % TRACE_HUE_BANDS.len(),
                                failed: false,
                                tokens: None,
                                cached_input: None,
                                cost_usd: None,
                                collapsed: false,
                            });
                            let st_idx = live_steps.len();
                            live_steps.push(AgentStepEntry {
                                id: sp_id,
                                kind: AgentStepKind::Thinking,
                                label: effective_label.clone(),
                                detail: None,
                                failed: false,
                                stderr: None,
                                memory_op: None,
                                previous_text: None,
                                duration_ms: None,
                            });
                            open_thought_span_idx = Some(sp_idx);
                            open_thought_step_idx = Some(st_idx);
                            last_thought_heading = heading;
                        } else if !heading.is_empty() && heading != last_thought_heading {
                            last_thought_heading = heading;
                            if let Some(sp_idx) = open_thought_span_idx {
                                if let Some(sp) = trace_spans.get_mut(sp_idx) {
                                    sp.label = effective_label.clone();
                                    sp.end_ms = now_ms;
                                }
                            }
                            if let Some(st_idx) = open_thought_step_idx {
                                if let Some(step) = live_steps.get_mut(st_idx) {
                                    step.label = effective_label.clone();
                                }
                            }
                        } else if let Some(sp_idx) = open_thought_span_idx {
                            if let Some(sp) = trace_spans.get_mut(sp_idx) {
                                sp.end_ms = now_ms;
                            }
                        }

                        if last_stream_flush.elapsed() >= stream_flush_interval
                            || started_new_section
                        {
                            last_stream_flush = std::time::Instant::now();
                            let steps_snap = live_steps.clone();
                            let detail_lbl = effective_label;
                            let _ = weak.update(app, |shell, cx| {
                                if !fence.is_valid(shell) {
                                    return;
                                }
                                shell.mirror_point_and_chat_progress(
                                    chat_id,
                                    turn_seq,
                                    Some(detail_lbl.clone()),
                                );
                                shell.stage.update(cx, |st, st_cx| {
                                    if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                                        st.set_live_agent_steps(steps_snap);
                                        st.set_bot_activity("thinking", Some(detail_lbl));
                                        st_cx.notify();
                                    }
                                });
                            });
                        }
                    }
                    Ok(HermesEvent::CommentaryDelta {
                        item_id,
                        accumulated,
                        ..
                    }) => {
                        close_open_thought(
                            now_ms,
                            &mut open_thought_span_idx,
                            &mut open_thought_step_idx,
                            &mut trace_spans,
                            &mut live_steps,
                        );
                        thought_buf.clear();
                        last_thought_heading.clear();

                        let entry = commentary_nonces.entry(item_id).or_insert_with(|| {
                            let n = (client.next_client_nonce() & (i64::MAX as u64)).max(1);
                            (n, now_ms, String::new())
                        });
                        let nonce = entry.0;
                        let trimmed_acc = accumulated.trim();
                        if !trimmed_acc.is_empty() {
                            entry.2 = trimmed_acc.to_string();
                        }
                        if last_stream_flush.elapsed() >= stream_flush_interval
                            && !trimmed_acc.is_empty()
                        {
                            last_stream_flush = std::time::Instant::now();
                            let ts = format_authoritative_timestamp(Some(
                                chrono::Utc::now().timestamp_millis(),
                            ));
                            let txt = trimmed_acc.to_string();
                            let name = bot_name_ui.clone();
                            let init = bot_initials.clone();
                            let _ = weak.update(app, |shell, cx| {
                                if !fence.is_valid(shell) || !is_current_turn() {
                                    return;
                                }
                                shell.mirror_point_and_chat_text_delta(chat_id, turn_seq, &txt);
                                shell.stage.update(cx, |st, st_cx| {
                                    st.upsert_streaming_bot_message_in_thread(
                                        chat_id,
                                        target_thread_id.as_deref(),
                                        nonce,
                                        sender_uid,
                                        &name,
                                        &init,
                                        bot_color,
                                        &ts,
                                        txt,
                                    );
                                    if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                                        st.ensure_streaming_reveal_ticker(st_cx);
                                    }
                                    st_cx.notify();
                                });
                            });
                        }
                    }
                    Ok(HermesEvent::Commentary { item_id, text }) => {
                        close_open_thought(
                            now_ms,
                            &mut open_thought_span_idx,
                            &mut open_thought_step_idx,
                            &mut trace_spans,
                            &mut live_steps,
                        );
                        thought_buf.clear();
                        last_thought_heading.clear();

                        let trimmed = text.trim().to_string();
                        if trimmed.is_empty() {
                            commentary_nonces.remove(&item_id);
                            continue;
                        }
                        // Reuse streaming bubble nonce for either phase-aware commentary or
                        // non-phase pre-tool TextDelta so there is zero duplicate bubble!
                        // When phase-aware commentary arrives, also detach any stale earlier
                        // `active_text_stream_nonce` so a later `Done` never overwrites an older
                        // bubble positioned above this commentary.
                        let (nonce, start_ms) = if let Some((n, st_ms, _)) =
                            commentary_nonces.remove(&item_id)
                        {
                            active_text_stream_nonce = None;
                            active_text_stream_start_ms = None;
                            active_text_accumulated.clear();
                            (n, st_ms)
                        } else if let Some(stream_nonce) = active_text_stream_nonce.take() {
                            let st_ms = active_text_stream_start_ms
                                .take()
                                .unwrap_or(now_ms.saturating_sub(20));
                            active_text_accumulated.clear();
                            (stream_nonce, st_ms)
                        } else {
                            let n = (client.next_client_nonce() & (i64::MAX as u64)).max(1);
                            (n, now_ms.saturating_sub(20))
                        };

                        span_seq += 1;
                        trace_spans.push(TraceSpanItem {
                            id: format!("commentary-{span_seq}"),
                            parent_id: None,
                            depth: 0,
                            kind: TraceSpanKind::Model,
                            icon: TraceSpanIcon::Text,
                            label: truncate_preview(&trimmed, 42),
                            detail: None,
                            start_ms,
                            end_ms: now_ms.max(start_ms.saturating_add(10)),
                            hue_band: TraceSpanKind::Model.default_hue_band()
                                % TRACE_HUE_BANDS.len(),
                            failed: false,
                            tokens: None,
                            cached_input: None,
                            cost_usd: None,
                            collapsed: false,
                        });

                        last_commentary_nonce = Some(nonce);
                        last_commentary_text = Some(trimmed.clone());

                        let ts = format_authoritative_timestamp(Some(
                            chrono::Utc::now().timestamp_millis(),
                        ));
                        let txt_ui = trimmed.clone();
                        let name = bot_name_ui.clone();
                        let init = bot_initials.clone();
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) || !is_current_turn() {
                                return;
                            }
                            shell.mirror_point_and_chat_text_delta(chat_id, turn_seq, &txt_ui);
                            if !is_side_chat_turn {
                                shell.sidebar.update(cx, |sb, sb_cx| {
                                    if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == chat_id)
                                    {
                                        d.last_message =
                                            super::shell_pts_updates::format_sidebar_preview(
                                                &txt_ui,
                                            );
                                        d.timestamp = ts.clone();
                                        d.delivery_status = DialogDeliveryStatus::Read;
                                    }
                                    sb_cx.notify();
                                });
                            }
                            shell.stage.update(cx, |st, st_cx| {
                                st.finalize_streaming_bot_message_in_thread(
                                    chat_id,
                                    target_thread_id.as_deref(),
                                    nonce,
                                    sender_uid,
                                    &name,
                                    &init,
                                    bot_color,
                                    &ts,
                                    txt_ui,
                                );
                                st_cx.notify();
                            });
                            if let Some(ref tid) = target_thread_id {
                                shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                            }
                        });

                        // Archive each staged Main Chat update bubble in strict FIFO chat commit
                        // order; Side Chats are strictly locally isolated and persisted in SQLite.
                        if !is_side_chat_turn && is_current_turn() {
                            let commit_ticket = chat_commit_chain.enqueue(chat_id);
                            spawn_archive_bubble(
                                nonce,
                                trimmed,
                                commit_ticket,
                                weak.clone(),
                                app,
                                fence.clone(),
                                runtime.clone(),
                                remapped_nonces.clone(),
                            );
                        }
                    }
                    Ok(HermesEvent::PlanUpdated { title, steps }) => {
                        if steps.len() < 2 {
                            continue;
                        }
                        let mapped_steps: Vec<AgentPlanStepItem> = steps
                            .into_iter()
                            .map(|s| AgentPlanStepItem {
                                id: s.id,
                                text: s.text,
                                status: match s.status {
                                    HermesPlanStepStatus::Pending => AgentPlanStepStatus::Pending,
                                    HermesPlanStepStatus::InProgress => {
                                        AgentPlanStepStatus::InProgress
                                    }
                                    HermesPlanStepStatus::Completed => {
                                        AgentPlanStepStatus::Completed
                                    }
                                },
                            })
                            .collect();
                        if let Some(t) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            activity_topic_title = t.to_string();
                        }
                        let plan_done = mapped_steps
                            .iter()
                            .filter(|s| s.status == AgentPlanStepStatus::Completed)
                            .count();
                        let plan_total = mapped_steps.len();
                        let active_step_txt = mapped_steps
                            .iter()
                            .find(|s| s.status == AgentPlanStepStatus::InProgress)
                            .or_else(|| {
                                mapped_steps
                                    .iter()
                                    .find(|s| s.status == AgentPlanStepStatus::Pending)
                            })
                            .map(|s| s.text.trim().to_string())
                            .filter(|s| !s.is_empty());
                        let plan_summary = match active_step_txt {
                            Some(cur) if is_zh => format!("已完成 {plan_done}/{plan_total} 步 · {cur}"),
                            Some(cur) => format!("Completed {plan_done}/{plan_total} · {cur}"),
                            None if is_zh => format!("已完成 {plan_done}/{plan_total} 步"),
                            None => format!("Completed {plan_done}/{plan_total} steps"),
                        };
                        let need_seed_plan_topic = !activity_topic_created;
                        let plan_topic_id = activity_topic_id.clone();
                        let plan_topic_title = activity_topic_title.clone();
                        let plan_prompt_preview = activity_prompt_preview.clone();
                        let plan_ts_ms = chrono::Utc::now().timestamp_millis();
                        let plan_model = AgentPlanCardModel {
                            plan_id: format!("{turn_id_for_plan}:plan"),
                            title,
                            steps: mapped_steps,
                            collapsed: false,
                        };
                        let ts = format_authoritative_timestamp(Some(plan_ts_ms));
                        let name = bot_name_ui.clone();
                        let init = bot_initials.clone();
                        let existing_plan_id = active_plan_card_id;
                        let resolved_id = weak
                            .update(app, |shell, cx| {
                                if !fence.is_valid(shell) {
                                    return None;
                                }
                                if bot_user_id > 0 {
                                    let store = shell.ensure_fabushi_harness().activity_store();
                                    let _ = store.upsert_topic(UpsertBotActivityTopicInput {
                                        topic_id: plan_topic_id.clone(),
                                        bot_id: bot_user_id.to_string(),
                                        kind: BotActivityKind::Chat,
                                        title: plan_topic_title.clone(),
                                        summary: plan_summary.clone(),
                                        status: BotActivityStatus::Running,
                                        is_scheduled: false,
                                        source_ref: Some(plan_topic_id.clone()),
                                        created_at_ms: Some(activity_topic_started_ms),
                                        updated_at_ms: Some(plan_ts_ms),
                                    });
                                    if need_seed_plan_topic {
                                        let _ = store.record(RecordBotActivityInput {
                                            bot_id: bot_user_id.to_string(),
                                            kind: BotActivityKind::Chat,
                                            title: if is_zh {
                                                "任务已发起".to_string()
                                            } else {
                                                "Task initiated".to_string()
                                            },
                                            detail: plan_prompt_preview.clone(),
                                            status: BotActivityStatus::Completed,
                                            source_ref: Some(plan_topic_id.clone()),
                                            topic_id: Some(plan_topic_id.clone()),
                                            created_at_ms: Some(activity_topic_started_ms),
                                        });
                                    }
                                    if shell
                                        .active_fabushi_bot_for_fusion(cx)
                                        .is_some_and(|fab| fab.bot_user_id == bot_user_id)
                                    {
                                        shell.refresh_active_bot_fusion_snapshot(cx);
                                    }
                                }
                                let reused_id = existing_plan_id.or_else(|| {
                                    shell
                                        .stage
                                        .read(cx)
                                        .find_recent_active_plan_card_in_thread(
                                            chat_id,
                                            target_thread_id.as_deref(),
                                            sender_uid,
                                        )
                                });
                                let card_local_id = reused_id.unwrap_or_else(|| {
                                    shell
                                        .bot_browser
                                        .allocate_local_msg_id(&plan_model.plan_id, chat_id)
                                });
                                let collapsed_ids = shell.stage.update(cx, |st, st_cx| {
                                    let collapsed = if reused_id.is_none() {
                                        st.collapse_agent_plan_cards_in_thread_returning_ids(
                                            chat_id,
                                            target_thread_id.as_deref(),
                                            Some(card_local_id),
                                        )
                                    } else {
                                        Vec::new()
                                    };
                                    st.upsert_agent_plan_card_in_thread(
                                        chat_id,
                                        target_thread_id.as_deref(),
                                        card_local_id,
                                        sender_uid,
                                        &name,
                                        &init,
                                        bot_color,
                                        &ts,
                                        plan_model,
                                    );
                                    st_cx.notify();
                                    collapsed
                                });
                                if let Some(ref tid) = target_thread_id {
                                    shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                                } else {
                                    for old_id in collapsed_ids {
                                        shell.persist_local_chat_message_from_stage(
                                            chat_id, old_id, cx,
                                        );
                                    }
                                    shell.persist_local_chat_message_from_stage(
                                        chat_id,
                                        card_local_id,
                                        cx,
                                    );
                                }
                                Some(card_local_id)
                            })
                            .ok()
                            .flatten();
                        if bot_user_id > 0 {
                            activity_topic_created = true;
                        }
                        if let Some(id) = resolved_id {
                            active_plan_card_id = Some(id);
                        }
                    }
                    Ok(HermesEvent::ToolStart {
                        tool_call_id,
                        tool_name,
                        arguments,
                    }) => {
                        close_open_thought(
                            now_ms,
                            &mut open_thought_span_idx,
                            &mut open_thought_step_idx,
                            &mut trace_spans,
                            &mut live_steps,
                        );
                        thought_buf.clear();
                        last_thought_heading.clear();

                        // Detach any earlier streaming text bubble so post-tool text starts clean,
                        // finalizing & archiving its full buffered text if it was already rendered on stage.
                        let mut detached_stage_bubbles: Vec<(u64, String)> = Vec::new();
                        for (_, (c_nonce, _, c_txt)) in commentary_nonces.drain() {
                            if !c_txt.trim().is_empty() {
                                detached_stage_bubbles.push((c_nonce, c_txt));
                            }
                        }
                        if let Some(prev_nonce) = active_text_stream_nonce.take() {
                            let trimmed = active_text_accumulated.trim().to_string();
                            if !trimmed.is_empty() {
                                detached_stage_bubbles.push((prev_nonce, trimmed));
                            }
                        }
                        active_text_stream_start_ms = None;
                        active_text_accumulated.clear();

                        let (human_label, activity_kind) =
                            if let Some(short) = extract_projected_miniapp_short_name(&tool_name) {
                                let title_opt = miniapp_titles_by_short
                                    .get(&short.to_ascii_lowercase())
                                    .map(String::as_str);
                                let display =
                                    format_miniapp_tool_display_label(&tool_name, title_opt);
                                (
                                    if is_zh {
                                        format!("正在执行 {display}")
                                    } else {
                                        format!("Running {display}")
                                    },
                                    "tool",
                                )
                            } else {
                                human_step_label(&tool_name, &arguments, is_zh)
                            };
                        let step_detail = extract_step_detail(&tool_name, &arguments);
                        let trace_label = step_detail
                            .clone()
                            .unwrap_or_else(|| human_label.clone());
                        let trace_icon = tool_name_to_trace_icon(&tool_name);

                        let step_idx = live_steps.len();
                        live_steps.push(AgentStepEntry {
                            id: tool_call_id.clone(),
                            kind: AgentStepKind::Progress,
                            label: human_label.clone(),
                            detail: step_detail,
                            failed: false,
                            stderr: None,
                            memory_op: None,
                            previous_text: None,
                            duration_ms: None,
                        });

                        let sp_idx = trace_spans.len();
                        trace_spans.push(TraceSpanItem {
                            id: tool_call_id.clone(),
                            parent_id: None,
                            depth: 0,
                            kind: TraceSpanKind::Tool,
                            icon: trace_icon,
                            label: trace_label,
                            detail: None,
                            start_ms: now_ms,
                            end_ms: now_ms,
                            hue_band: (TraceSpanKind::Tool.default_hue_band() + sp_idx)
                                % TRACE_HUE_BANDS.len(),
                            failed: false,
                            tokens: None,
                            cached_input: None,
                            cost_usd: None,
                            collapsed: false,
                        });
                        open_tools.insert(tool_call_id, (step_idx, sp_idx, now_ms));

                        let steps_snap = live_steps.clone();
                        let act_detail = human_label.clone();
                        let typing_txt = human_label;
                        let name = bot_name_ui.clone();
                        let init = bot_initials.clone();
                        let ts = format_authoritative_timestamp(Some(
                            chrono::Utc::now().timestamp_millis(),
                        ));
                        let finalized_for_archive = weak
                            .update(app, |shell, cx| {
                                if !fence.is_valid(shell) || !is_current_turn() {
                                    return Vec::new();
                                }
                                shell.mirror_point_and_chat_progress(
                                    chat_id,
                                    turn_seq,
                                    Some(act_detail.clone()),
                                );
                                if !is_side_chat_turn {
                                    shell.sidebar.update(cx, |sb, sb_cx| {
                                        sb.set_typing(chat_id, Some(typing_txt));
                                        sb_cx.notify();
                                    });
                                }
                                let to_archive = shell.stage.update(cx, |st, st_cx| {
                                    let mut changed = false;
                                    let mut to_archive = Vec::new();
                                    for (prev_nonce, prev_txt) in detached_stage_bubbles {
                                        if st.has_message_in_thread(
                                            chat_id,
                                            target_thread_id.as_deref(),
                                            prev_nonce,
                                        ) {
                                            st.finalize_streaming_bot_message_in_thread(
                                                chat_id,
                                                target_thread_id.as_deref(),
                                                prev_nonce,
                                                sender_uid,
                                                &name,
                                                &init,
                                                bot_color,
                                                &ts,
                                                prev_txt.clone(),
                                            );
                                            to_archive.push((prev_nonce, prev_txt));
                                            changed = true;
                                        }
                                    }
                                    if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                                        st.flush_streaming_reveal();
                                        st.set_live_agent_steps(steps_snap);
                                        st.set_bot_activity(activity_kind, Some(act_detail));
                                        changed = true;
                                    }
                                    if changed {
                                        st_cx.notify();
                                    }
                                    to_archive
                                });
                                if !to_archive.is_empty() {
                                    if let Some(ref tid) = target_thread_id {
                                        shell.persist_side_chat_messages_for_thread(
                                            chat_id, tid, cx,
                                        );
                                    }
                                }
                                to_archive
                            })
                            .unwrap_or_default();
                        if is_current_turn() {
                            for (arch_nonce, arch_txt) in finalized_for_archive {
                                last_commentary_nonce = Some(arch_nonce);
                                last_commentary_text = Some(arch_txt.clone());
                                if !is_side_chat_turn {
                                    let commit_ticket = chat_commit_chain.enqueue(chat_id);
                                    spawn_archive_bubble(
                                        arch_nonce,
                                        arch_txt,
                                        commit_ticket,
                                        weak.clone(),
                                        app,
                                        fence.clone(),
                                        runtime.clone(),
                                        remapped_nonces.clone(),
                                    );
                                }
                            }
                        }
                    }
                    Ok(HermesEvent::ToolResult {
                        tool_call_id,
                        tool_name,
                        success,
                        output,
                        duration_ms,
                        ..
                    }) => {
                        let stderr_opt = (!success).then(|| truncate_stderr_snippet(&output));
                        let mut activity_step_label: Option<String> = None;
                        let mut activity_step_detail: Option<String> = None;
                        if let Some((step_idx, sp_idx, start_ms)) = open_tools.remove(&tool_call_id)
                        {
                            let mut finished_label_for_span: Option<String> = None;
                            if let Some(step) = live_steps.get_mut(step_idx) {
                                step.duration_ms = Some(duration_ms);
                                step.failed = !success;
                                step.stderr = stderr_opt.clone();
                                step.label = completed_step_label(
                                    &step.label,
                                    &tool_name,
                                    &output,
                                    success,
                                    is_zh,
                                );
                                step.detail = enrich_completed_step_detail(
                                    step.detail.as_deref(),
                                    &tool_name,
                                    &output,
                                    success,
                                );
                                finished_label_for_span = Some(step.label.clone());
                                activity_step_label = Some(step.label.clone());
                                activity_step_detail = step.detail.clone();
                            }
                            if let Some(sp) = trace_spans.get_mut(sp_idx) {
                                sp.end_ms = now_ms
                                    .max(start_ms.saturating_add(duration_ms.max(1)));
                                sp.failed = !success;
                                if let Some(lbl) = finished_label_for_span {
                                    if sp.label.starts_with("正在") || sp.label.starts_with("Running ") {
                                        sp.label = lbl;
                                    }
                                }
                                if stderr_opt.is_some() {
                                    sp.detail = stderr_opt.clone();
                                }
                            }
                        }

                        let review_lbl =
                            if let Some(short) = extract_projected_miniapp_short_name(&tool_name) {
                                let title_opt = miniapp_titles_by_short
                                    .get(&short.to_ascii_lowercase())
                                    .map(String::as_str);
                                let display =
                                    format_miniapp_tool_display_label(&tool_name, title_opt);
                                if is_zh {
                                    format!("已完成 {display}，正在整理结果…")
                                } else {
                                    format!("Finished {display}, reviewing…")
                                }
                            } else {
                                tool_review_label(&tool_name, is_zh)
                            };
                        let activity_kind = classify_tool_activity_kind(&tool_name);
                        let raw_activity_title = format_completed_tool_activity_title(
                            activity_step_label.as_deref(),
                            &tool_name,
                        );
                        let activity_title = humanize_tool_activity_title(
                            &raw_activity_title,
                            Some(&tool_name),
                            is_zh,
                        );
                        let activity_detail = if !success {
                            stderr_opt.unwrap_or_else(|| truncate_stderr_snippet(&output))
                        } else {
                            activity_step_detail
                                .as_deref()
                                .map(str::trim)
                                .filter(|d| !d.is_empty())
                                .map(|d| collapse_and_truncate_single_line(d, 140))
                                .filter(|d| !d.is_empty())
                                .unwrap_or_else(|| {
                                    extract_tool_output_activity_snippet(&output, 140)
                                })
                        };
                        let should_sync_workflows = success
                            && matches!(
                                tool_name.as_str(),
                                "workflow_manage" | "cronjob_manage"
                            );
                        let activity_source_ref = Some(tool_name);
                        let activity_ts_ms = chrono::Utc::now().timestamp_millis();
                        let need_seed_topic = !activity_topic_created;
                        let turn_topic_id = activity_topic_id.clone();
                        let turn_topic_title = activity_topic_title.clone();
                        let turn_prompt_preview = activity_prompt_preview.clone();
                        let live_topic_summary = if !activity_detail.trim().is_empty() {
                            format!("{activity_title} · {}", activity_detail.trim())
                        } else {
                            activity_title.clone()
                        };
                        let steps_snap = live_steps.clone();
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) || !is_current_turn() {
                                return;
                            }
                            shell.mirror_point_and_chat_progress(
                                chat_id,
                                turn_seq,
                                Some(review_lbl.clone()),
                            );
                            if !is_side_chat_turn {
                                shell.sidebar.update(cx, |sb, sb_cx| {
                                    sb.set_typing(chat_id, Some(review_lbl.clone()));
                                    sb_cx.notify();
                                });
                            }
                            shell.stage.update(cx, |st, st_cx| {
                                if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                                    st.set_live_agent_steps(steps_snap);
                                    st.set_bot_activity("thinking", Some(review_lbl));
                                    st_cx.notify();
                                }
                            });
                            if bot_user_id > 0 {
                                let store = shell.ensure_fabushi_harness().activity_store();
                                let _ = store.upsert_topic(UpsertBotActivityTopicInput {
                                    topic_id: turn_topic_id.clone(),
                                    bot_id: bot_user_id.to_string(),
                                    kind: BotActivityKind::Chat,
                                    title: turn_topic_title.clone(),
                                    summary: live_topic_summary.clone(),
                                    status: BotActivityStatus::Running,
                                    is_scheduled: false,
                                    source_ref: Some(turn_topic_id.clone()),
                                    created_at_ms: Some(activity_topic_started_ms),
                                    updated_at_ms: Some(activity_ts_ms),
                                });
                                if need_seed_topic {
                                    let _ = store.record(RecordBotActivityInput {
                                        bot_id: bot_user_id.to_string(),
                                        kind: BotActivityKind::Chat,
                                        title: if is_zh {
                                            "任务已发起".to_string()
                                        } else {
                                            "Task initiated".to_string()
                                        },
                                        detail: turn_prompt_preview.clone(),
                                        status: BotActivityStatus::Completed,
                                        source_ref: Some(turn_topic_id.clone()),
                                        topic_id: Some(turn_topic_id.clone()),
                                        created_at_ms: Some(activity_topic_started_ms),
                                    });
                                }
                                let _ = store.record(RecordBotActivityInput {
                                    bot_id: bot_user_id.to_string(),
                                    kind: activity_kind,
                                    title: activity_title,
                                    detail: activity_detail,
                                    status: if success {
                                        BotActivityStatus::Completed
                                    } else {
                                        BotActivityStatus::Failed
                                    },
                                    source_ref: activity_source_ref,
                                    topic_id: Some(turn_topic_id),
                                    created_at_ms: Some(activity_ts_ms),
                                });
                            }
                            if should_sync_workflows {
                                shell.sync_local_workflows_to_tasks_workspace(cx);
                            }
                            if bot_user_id > 0
                                && shell
                                    .active_fabushi_bot_for_fusion(cx)
                                    .is_some_and(|fab| fab.bot_user_id == bot_user_id)
                            {
                                shell.refresh_active_bot_fusion_snapshot(cx);
                            }
                        });
                        if bot_user_id > 0 {
                            activity_topic_created = true;
                            activity_steps_recorded += 1;
                        }
                    }
                    Ok(HermesEvent::TextDelta { accumulated, .. }) => {
                        close_open_thought(
                            now_ms,
                            &mut open_thought_span_idx,
                            &mut open_thought_step_idx,
                            &mut trace_spans,
                            &mut live_steps,
                        );
                        thought_buf.clear();
                        last_thought_heading.clear();

                        active_text_accumulated = accumulated;
                        if active_text_stream_start_ms.is_none() {
                            active_text_stream_start_ms = Some(now_ms);
                        }
                        if active_text_accumulated.trim().is_empty() {
                            continue;
                        }
                        let nonce = *active_text_stream_nonce.get_or_insert_with(|| {
                            (client.next_client_nonce() & (i64::MAX as u64)).max(1)
                        });
                        if last_stream_flush.elapsed() >= stream_flush_interval {
                            last_stream_flush = std::time::Instant::now();
                            let ts = format_authoritative_timestamp(Some(
                                chrono::Utc::now().timestamp_millis(),
                            ));
                            let txt = active_text_accumulated.trim_start().to_string();
                            let name = bot_name_ui.clone();
                            let init = bot_initials.clone();
                            let _ = weak.update(app, |shell, cx| {
                                if !fence.is_valid(shell) || !is_current_turn() {
                                    return;
                                }
                                shell.mirror_point_and_chat_text_delta(chat_id, turn_seq, &txt);
                                shell.stage.update(cx, |st, st_cx| {
                                    st.upsert_streaming_bot_message_in_thread(
                                        chat_id,
                                        target_thread_id.as_deref(),
                                        nonce,
                                        sender_uid,
                                        &name,
                                        &init,
                                        bot_color,
                                        &ts,
                                        txt,
                                    );
                                    if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                                        st.ensure_streaming_reveal_ticker(st_cx);
                                    }
                                    st_cx.notify();
                                });
                            });
                        }
                    }
                    Ok(HermesEvent::TurnSleeping {
                        watch_id,
                        label,
                        targets_summary,
                        ..
                    }) => {
                        turn_entered_sleep = true;
                        sleep_watch_id = Some(watch_id.clone());
                        let detail = if is_zh {
                            format!("后台监听中 · {label}")
                        } else {
                            format!("Watching in background · {label}")
                        };
                        sleep_status_detail = Some(detail.clone());
                        span_seq += 1;
                        trace_spans.push(TraceSpanItem {
                            id: format!("sleep-{span_seq}"),
                            parent_id: None,
                            depth: 0,
                            kind: TraceSpanKind::Waiting,
                            icon: TraceSpanIcon::Tool,
                            label: detail.clone(),
                            detail: (!targets_summary.trim().is_empty()).then_some(targets_summary),
                            start_ms: now_ms,
                            end_ms: now_ms.saturating_add(1),
                            hue_band: TraceSpanKind::Waiting.default_hue_band()
                                % TRACE_HUE_BANDS.len(),
                            failed: false,
                            tokens: None,
                            cached_input: None,
                            cost_usd: None,
                            collapsed: false,
                        });
                        live_steps.push(AgentStepEntry {
                            id: format!("sleep-step-{span_seq}"),
                            kind: AgentStepKind::Progress,
                            label: detail.clone(),
                            detail: None,
                            failed: false,
                            stderr: None,
                            memory_op: None,
                            previous_text: None,
                            duration_ms: None,
                        });
                        let steps_snap = live_steps.clone();
                        let sleep_wid = watch_id;
                        let sleep_tid = activity_topic_id.clone();
                        let sleep_ttitle = activity_topic_title.clone();
                        let sleep_prompt_preview = activity_prompt_preview.clone();
                        let need_seed_sleep_topic = !activity_topic_created;
                        let sleep_ts_ms = chrono::Utc::now().timestamp_millis();
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            if bot_user_id > 0 {
                                let bid_str = bot_user_id.to_string();
                                shell.bot_browser.watch_activity_topics.insert(
                                    sleep_wid.clone(),
                                    (bid_str.clone(), sleep_tid.clone(), chat_id),
                                );
                                let watch_still_live = shell
                                    .bot_browser
                                    .local_fabushi
                                    .as_ref()
                                    .is_some_and(|h| {
                                        h.watch_runtime()
                                            .get_task(&sleep_wid)
                                            .is_some_and(|t| t.is_active())
                                    })
                                    || shell
                                        .bot_browser
                                        .pending_watch_wakeups
                                        .values()
                                        .any(|q| q.iter().any(|w| w.watch_id == sleep_wid));
                                if watch_still_live {
                                    let store = shell.ensure_fabushi_harness().activity_store();
                                    let _ = store.upsert_topic(UpsertBotActivityTopicInput {
                                        topic_id: sleep_tid.clone(),
                                        bot_id: bid_str.clone(),
                                        kind: BotActivityKind::Chat,
                                        title: sleep_ttitle,
                                        summary: detail.clone(),
                                        status: BotActivityStatus::Running,
                                        is_scheduled: false,
                                        source_ref: Some(sleep_tid.clone()),
                                        created_at_ms: Some(activity_topic_started_ms),
                                        updated_at_ms: Some(sleep_ts_ms),
                                    });
                                    if need_seed_sleep_topic {
                                        let _ = store.record(RecordBotActivityInput {
                                            bot_id: bid_str,
                                            kind: BotActivityKind::Chat,
                                            title: if is_zh {
                                                "任务已发起".to_string()
                                            } else {
                                                "Task initiated".to_string()
                                            },
                                            detail: sleep_prompt_preview,
                                            status: BotActivityStatus::Completed,
                                            source_ref: Some(sleep_tid.clone()),
                                            topic_id: Some(sleep_tid.clone()),
                                            created_at_ms: Some(activity_topic_started_ms),
                                        });
                                    }
                                    if shell
                                        .active_fabushi_bot_for_fusion(cx)
                                        .is_some_and(|fab| fab.bot_user_id == bot_user_id)
                                    {
                                        shell.refresh_active_bot_fusion_snapshot(cx);
                                    }
                                }
                            }
                            if !is_side_chat_turn {
                                shell.sidebar.update(cx, |sb, sb_cx| {
                                    sb.set_typing(chat_id, None);
                                    sb.set_bot_execution_state(chat_id, "waiting");
                                    sb_cx.notify();
                                });
                            }
                            let viewing = shell.stage.update(cx, |st, st_cx| {
                                if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                                    st.set_live_agent_steps(steps_snap);
                                    st.set_bot_activity("sleeping", Some(detail));
                                    st_cx.notify();
                                    true
                                } else {
                                    false
                                }
                            });
                            if viewing {
                                shell.composer.update(cx, |c, ccx| {
                                    c.set_agent_busy(false);
                                    ccx.notify();
                                });
                            }
                            cx.notify();
                        });
                        if bot_user_id > 0 {
                            activity_topic_created = true;
                        }
                    }
                    Ok(HermesEvent::Done {
                        response_text,
                        iterations,
                        tool_calls_count,
                        usage,
                        ..
                    }) => {
                        turn_finished = true;
                        {
                            let mut guard = active_turns_arc.lock();
                            if guard
                                .get(&turn_key)
                                .is_some_and(|(seq, _)| *seq == turn_seq)
                            {
                                guard.remove(&turn_key);
                            }
                        }
                        {
                            let mut tguard = active_turn_topics_arc.lock();
                            if tguard
                                .get(&turn_key)
                                .is_some_and(|(seq, _, _)| *seq == turn_seq)
                            {
                                tguard.remove(&turn_key);
                            }
                        }
                        if !is_current_turn() {
                            if activity_topic_created && bot_user_id > 0 {
                                let orphan_tid = activity_topic_id.clone();
                                let orphan_bid = bot_user_id.to_string();
                                let _ = weak.update(app, |shell, cx| {
                                    if fence.is_valid(shell) {
                                        shell.finalize_activity_topic_if_orphaned(
                                            &orphan_bid,
                                            &orphan_tid,
                                            BotActivityStatus::Completed,
                                            None,
                                            cx,
                                        );
                                    }
                                });
                            }
                            break;
                        }
                        close_open_thought(
                            now_ms,
                            &mut open_thought_span_idx,
                            &mut open_thought_step_idx,
                            &mut trace_spans,
                            &mut live_steps,
                        );
                        // Close any dangling open tool spans defensively
                        for (_, (step_idx, sp_idx, start_ms)) in open_tools.drain() {
                            let dur = now_ms.saturating_sub(start_ms);
                            if let Some(step) = live_steps.get_mut(step_idx) {
                                step.duration_ms.get_or_insert(dur);
                                step.label = completed_step_label(
                                    &step.label,
                                    "",
                                    "",
                                    !step.failed,
                                    is_zh,
                                );
                            }
                            if let Some(sp) = trace_spans.get_mut(sp_idx) {
                                sp.end_ms = now_ms.max(sp.start_ms.saturating_add(1));
                            }
                        }

                        let reply_text = if response_text.trim().is_empty() {
                            active_text_accumulated.trim().to_string()
                        } else {
                            response_text.trim().to_string()
                        };
                        let total_duration_ms = now_ms.max(1);

                        let (can_reuse_last_commentary_slot, can_reuse_stream_slot) = weak
                            .read_with(app, |shell, cx| {
                                let st = shell.stage.read(cx);
                                let comm_ok = last_commentary_nonce.is_some_and(|cn| {
                                    let resolved =
                                        remapped_nonces.lock().get(&cn).copied().unwrap_or(cn);
                                    st.is_latest_message_in_thread(
                                        chat_id,
                                        target_thread_id.as_deref(),
                                        resolved,
                                    )
                                });
                                let stream_ok = active_text_stream_nonce.is_some_and(|sn| {
                                    !st.has_message_in_thread(
                                        chat_id,
                                        target_thread_id.as_deref(),
                                        sn,
                                    ) || st.is_latest_message_in_thread(
                                        chat_id,
                                        target_thread_id.as_deref(),
                                        sn,
                                    )
                                });
                                (comm_ok, stream_ok)
                            })
                            .unwrap_or((true, true));

                        // Check if this turn ended with commentary-only text already shown in the
                        // latest bubble of this thread.
                        let reuse_last_commentary = can_reuse_last_commentary_slot
                            && (reply_text.is_empty()
                                || last_commentary_text
                                    .as_deref()
                                    .map(str::trim)
                                    .is_some_and(|c| c == reply_text.as_str()))
                            && last_commentary_nonce.is_some();

                        if !reply_text.is_empty() && !reuse_last_commentary {
                            span_seq += 1;
                            let ans_start = active_text_stream_start_ms
                                .take()
                                .unwrap_or_else(|| now_ms.saturating_sub(50));
                            trace_spans.push(TraceSpanItem {
                                id: format!("answer-{span_seq}"),
                                parent_id: None,
                                depth: 0,
                                kind: TraceSpanKind::Model,
                                icon: TraceSpanIcon::Text,
                                label: if is_zh {
                                    "回答".to_string()
                                } else {
                                    "Answer".to_string()
                                },
                                detail: None,
                                start_ms: ans_start,
                                end_ms: now_ms.max(ans_start.saturating_add(10)),
                                hue_band: TraceSpanKind::Model.default_hue_band()
                                    % TRACE_HUE_BANDS.len(),
                                failed: false,
                                tokens: (usage.total_tokens > 0).then_some(usage.total_tokens),
                                cached_input: (usage.cache_read_tokens > 0)
                                    .then_some(usage.cache_read_tokens),
                                cost_usd: (usage.estimated_cost_usd > 0.0)
                                    .then_some(usage.estimated_cost_usd),
                                collapsed: false,
                            });
                        }

                        let mut chunk_pairs: Vec<(u64, String)> = Vec::new();
                        if !reuse_last_commentary && !reply_text.is_empty() {
                            let chunks = split_text_chunks(&reply_text, 4096);
                            for (idx, chunk) in chunks.into_iter().enumerate() {
                                let nonce = if idx == 0 {
                                    let prev_opt = active_text_stream_nonce.take();
                                    if can_reuse_stream_slot {
                                        prev_opt.unwrap_or_else(|| {
                                            (client.next_client_nonce() & (i64::MAX as u64)).max(1)
                                        })
                                    } else {
                                        (client.next_client_nonce() & (i64::MAX as u64)).max(1)
                                    }
                                } else {
                                    (client.next_client_nonce() & (i64::MAX as u64)).max(1)
                                };
                                chunk_pairs.push((nonce, chunk));
                            }
                        }

                        let attach_target_nonce = if let Some((last_nonce, _)) = chunk_pairs.last()
                        {
                            Some(*last_nonce)
                        } else if let Some(cn) = last_commentary_nonce {
                            Some(remapped_nonces.lock().get(&cn).copied().unwrap_or(cn))
                        } else {
                            None
                        };

                        let model_spans_cnt = trace_spans
                            .iter()
                            .filter(|s| s.kind == TraceSpanKind::Model)
                            .count();
                        let tool_spans_cnt = trace_spans
                            .iter()
                            .filter(|s| s.kind == TraceSpanKind::Tool)
                            .count();
                        let failed_cnt = trace_spans.iter().filter(|s| s.failed).count();
                        let has_trace_payload = !live_steps.is_empty()
                            || !trace_spans.is_empty()
                            || tool_calls_count > 0;
                        let trace_state = has_trace_payload.then(|| TraceWaterfallState {
                            open: false,
                            title: if is_zh {
                                "追踪".to_string()
                            } else {
                                "Trace".to_string()
                            },
                            agent_name: bot_name_ui.clone(),
                            spans: trace_spans.clone(),
                            search_query: String::new(),
                            replay_speed: "1".to_string(),
                            replay_cursor_ms: 0,
                            playing: false,
                            total_tokens: usage.total_tokens,
                            cached_input_tokens: usage.cache_read_tokens,
                            total_cost_usd: usage.estimated_cost_usd,
                            llm_calls: iterations.max(model_spans_cnt),
                            tool_calls: tool_calls_count.max(tool_spans_cnt),
                            error_count: failed_cnt,
                            total_duration_ms_override: Some(total_duration_ms),
                            root_collapsed: false,
                            expanded_error_span_ids: std::collections::HashSet::new(),
                            selected_span_id: None,
                        });

                        let pairs_for_ui = chunk_pairs.clone();
                        let final_steps = live_steps.clone();
                        let session_for_cookies = session_id.clone();
                        let name = bot_name_ui.clone();
                        let init = bot_initials.clone();
                        let last_preview_text = pairs_for_ui
                            .last()
                            .map(|(_, t)| t.clone())
                            .or_else(|| last_commentary_text.clone());
                        let is_sleeping_done = turn_entered_sleep;
                        let sleep_detail_done = sleep_status_detail.clone();
                        let feed_turn_payload = (is_eligible_main_chat_turn && !is_sleeping_done)
                            .then(|| {
                                user_prompt_for_feed.clone().map(|user_message| {
                                    let joined_reply = pairs_for_ui
                                        .iter()
                                        .map(|(_, t)| t.trim())
                                        .filter(|t| !t.is_empty())
                                        .collect::<Vec<_>>()
                                        .join("\n\n");
                                    let assistant_reply = if !joined_reply.is_empty() {
                                        Some(joined_reply)
                                    } else {
                                        last_preview_text.clone()
                                    };
                                    fabushi_harness::feed::FeedMainChatTurn {
                                        session_id: session_id.clone(),
                                        user_message,
                                        assistant_reply,
                                        is_side_chat: false,
                                        thread_id: None,
                                        topic_id: None,
                                        is_group_room: false,
                                        occurred_at_ms: chrono::Utc::now().timestamp_millis(),
                                        thread_title: (!bot_name_ui.trim().is_empty())
                                            .then(|| bot_name_ui.clone()),
                                        bot_id: (bot_user_id > 0)
                                            .then(|| format!("b:{bot_user_id}")),
                                    }
                                })
                            })
                            .flatten();

                        let final_reply_for_point = if !reply_text.is_empty() {
                            reply_text.clone()
                        } else {
                            last_commentary_text.clone().unwrap_or_default()
                        };
                        let done_sleep_watch_id = sleep_watch_id.clone();
                        let done_topic_finalize = (activity_topic_created && bot_user_id > 0).then(|| {
                            let summary = if is_sleeping_done {
                                sleep_detail_done
                                    .as_deref()
                                    .map(|d| summarize_activity_text(d, 180))
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| summarize_activity_text(&final_reply_for_point, 180))
                            } else {
                                summarize_activity_text(&final_reply_for_point, 180)
                            };
                            let fallback_summary = if summary.is_empty() {
                                if is_zh {
                                    format!("已完成 {activity_steps_recorded} 个步骤")
                                } else {
                                    format!("Completed {activity_steps_recorded} steps")
                                }
                            } else {
                                summary
                            };
                            (
                                activity_topic_id.clone(),
                                activity_topic_title.clone(),
                                fallback_summary,
                                if is_sleeping_done {
                                    BotActivityStatus::Running
                                } else {
                                    BotActivityStatus::Completed
                                },
                                chrono::Utc::now().timestamp_millis(),
                            )
                        });
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) || !is_current_turn() {
                                return;
                            }
                            let sleeping_watch_still_live = if is_sleeping_done {
                                done_sleep_watch_id.as_deref().is_some_and(|wid| {
                                    shell
                                        .bot_browser
                                        .local_fabushi
                                        .as_ref()
                                        .is_some_and(|h| {
                                            h.watch_runtime()
                                                .get_task(wid)
                                                .is_some_and(|t| t.is_active())
                                        })
                                        || shell
                                            .bot_browser
                                            .pending_watch_wakeups
                                            .values()
                                            .any(|q| q.iter().any(|w| w.watch_id == wid))
                                })
                            } else {
                                false
                            };
                            let effective_sleeping_done =
                                is_sleeping_done && sleeping_watch_still_live;
                            if let Some((tid, ttitle, tsummary, tstatus, done_ms)) =
                                done_topic_finalize
                            {
                                let store = shell.ensure_fabushi_harness().activity_store();
                                if is_sleeping_done && !sleeping_watch_still_live {
                                    let _ = store.finalize_topic_if_active(
                                        &bot_user_id.to_string(),
                                        &tid,
                                        BotActivityStatus::Completed,
                                        None,
                                        done_ms,
                                    );
                                } else {
                                    let _ = store.upsert_topic(UpsertBotActivityTopicInput {
                                        topic_id: tid.clone(),
                                        bot_id: bot_user_id.to_string(),
                                        kind: BotActivityKind::Chat,
                                        title: ttitle,
                                        summary: tsummary,
                                        status: tstatus,
                                        is_scheduled: false,
                                        source_ref: Some(tid.clone()),
                                        created_at_ms: Some(activity_topic_started_ms),
                                        updated_at_ms: Some(done_ms),
                                    });
                                }
                                if shell
                                    .active_fabushi_bot_for_fusion(cx)
                                    .is_some_and(|fab| fab.bot_user_id == bot_user_id)
                                {
                                    shell.refresh_active_bot_fusion_snapshot(cx);
                                }
                            }
                            shell.prune_resolved_local_tool_approvals_for_chat(chat_id, cx);
                            shell.mirror_point_and_chat_turn_done(
                                chat_id,
                                turn_seq,
                                &final_reply_for_point,
                            );
                            if let Some(feed_turn) = feed_turn_payload {
                                let feed_svc =
                                    shell.ensure_fabushi_harness().feed_service().clone();
                                let _ = feed_svc.ingest_main_chat_signal(feed_turn);
                            }
                            let ts = format_authoritative_timestamp(Some(
                                chrono::Utc::now().timestamp_millis(),
                            ));
                            if !is_side_chat_turn {
                                shell.sidebar.update(cx, |sb, sb_cx| {
                                    sb.set_typing(chat_id, None);
                                    sb.set_bot_execution_state(
                                        chat_id,
                                        if effective_sleeping_done {
                                            "waiting"
                                        } else {
                                            "responded"
                                        },
                                    );
                                    if let Some(ref last_txt) = last_preview_text {
                                        if let Some(d) =
                                            sb.dialogs.iter_mut().find(|d| d.id == chat_id)
                                        {
                                            d.last_message =
                                                super::shell_pts_updates::format_sidebar_preview(
                                                    last_txt,
                                                );
                                            d.timestamp = ts.clone();
                                            d.delivery_status = DialogDeliveryStatus::Read;
                                        }
                                    }
                                    sb_cx.notify();
                                });
                            }
                            let (collapsed_plan_ids, viewing_target) =
                                shell.stage.update(cx, |st, st_cx| {
                                    let collapsed = if !effective_sleeping_done {
                                        st.collapse_agent_plan_cards_in_thread_returning_ids(
                                            chat_id,
                                            target_thread_id.as_deref(),
                                            None,
                                        )
                                    } else {
                                        Vec::new()
                                    };
                                    let viewing = st
                                        .is_viewing_thread(chat_id, target_thread_id.as_deref());
                                    if viewing {
                                        st.set_live_agent_steps(Vec::new());
                                        if effective_sleeping_done {
                                            st.set_bot_activity("sleeping", sleep_detail_done);
                                        } else {
                                            st.set_bot_activity("idle", None);
                                        }
                                        st.flush_streaming_reveal();
                                    }
                                    for (nonce, chunk_txt) in &pairs_for_ui {
                                        st.finalize_streaming_bot_message_in_thread(
                                            chat_id,
                                            target_thread_id.as_deref(),
                                            *nonce,
                                            sender_uid,
                                            &name,
                                            &init,
                                            bot_color,
                                            &ts,
                                            chunk_txt.clone(),
                                        );
                                    }
                                    if let Some(target_id) = attach_target_nonce {
                                        if !final_steps.is_empty() {
                                            st.attach_steps_to_message(target_id, final_steps);
                                        }
                                        if let Some(trace) = trace_state {
                                            st.attach_trace_to_message(
                                                target_id,
                                                trace,
                                                total_duration_ms,
                                            );
                                        }
                                    }
                                    st_cx.notify();
                                    (collapsed, viewing)
                                });
                            if let Some(ref tid) = target_thread_id {
                                shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                            } else {
                                for plan_id in collapsed_plan_ids {
                                    shell.persist_local_chat_message_from_stage(
                                        chat_id, plan_id, cx,
                                    );
                                }
                            }
                            if !effective_sleeping_done {
                                shell.complete_browser_subagent_activity_cards_for_chat(
                                    chat_id, cx,
                                );
                            }
                            if viewing_target {
                                shell.composer.update(cx, |c, ccx| {
                                    c.set_agent_busy(false);
                                    ccx.notify();
                                });
                            }
                            shell.push_browser_cookies_for_session_if_unlocked(
                                Some(session_for_cookies),
                                cx,
                            );
                            if shell.openbot_workspace.as_ref().is_some_and(|ws| {
                                ws.read(cx).active_page
                                    == crate::views::openbot::OpenBotPage::Usage
                            }) {
                                shell.refresh_openbot_usage_and_credits(cx);
                            } else {
                                shell.refresh_live_provider_usage_rings(cx);
                            }
                            if !effective_sleeping_done && !is_side_chat_turn {
                                cx.spawn(async move |weak_reset: WeakEntity<Self>,
                                                     app_reset: &mut AsyncApp| {
                                    app_reset
                                        .background_executor()
                                        .timer(Duration::from_secs(5))
                                        .await;
                                    let _ = weak_reset.update(app_reset, |shell_reset, cx_reset| {
                                        shell_reset.sidebar.update(cx_reset, |sb, sb_cx| {
                                            if sb
                                                .bot_execution_states
                                                .get(&chat_id)
                                                .is_some_and(|st| st == "responded")
                                            {
                                                sb.set_bot_execution_state(chat_id, "idle");
                                                sb_cx.notify();
                                            }
                                        });
                                    });
                                })
                                .detach();
                            }
                            if viewing_target {
                                shell.refresh_chat_context_usage(chat_id, cx);
                            }
                            if let Some(resume) = shell
                                .bot_browser
                                .pending_takeover_resumes
                                .remove(&turn_key)
                            {
                                shell.spawn_local_fabushi_turn_in_thread(
                                    chat_id,
                                    turn_key.1.clone(),
                                    resume.target,
                                    resume.hermes_session_id,
                                    resume.prompt,
                                    cx,
                                );
                            } else if !is_side_chat_turn {
                                if let Some(next_wakeup) = shell
                                    .bot_browser
                                    .pending_watch_wakeups
                                    .get_mut(&chat_id)
                                    .and_then(|q| q.pop_front())
                                {
                                    shell.handle_watch_wakeup_event(next_wakeup, cx);
                                } else {
                                    let _ =
                                        shell.drain_next_user_queued_message_if_idle(chat_id, cx);
                                }
                            }
                            cx.notify();
                        });

                        // Archive Main Chat final answer chunks in strict FIFO chat commit order;
                        // Side Chats are strictly locally isolated and persisted in SQLite.
                        if !is_side_chat_turn && is_current_turn() {
                            for (nonce, chunk_txt) in chunk_pairs {
                                let commit_ticket = chat_commit_chain.enqueue(chat_id);
                                spawn_archive_bubble(
                                    nonce,
                                    chunk_txt,
                                    commit_ticket,
                                    weak.clone(),
                                    app,
                                    fence.clone(),
                                    runtime.clone(),
                                    remapped_nonces.clone(),
                                );
                            }
                        }
                        break;
                    }
                    Ok(HermesEvent::BrowserSubagentStep {
                        subagent_session_id,
                        browser_session_id,
                        step_index,
                        operation,
                        target,
                        status,
                        screenshot_path,
                    }) => {
                        let thread_clone = target_thread_id.clone();
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) || !is_current_turn() {
                                return;
                            }
                            shell.handle_browser_subagent_step_event_in_thread(
                                chat_id,
                                thread_clone,
                                subagent_session_id,
                                browser_session_id,
                                step_index,
                                operation,
                                target,
                                status,
                                screenshot_path,
                                cx,
                            );
                        });
                    }
                    Ok(HermesEvent::BrowserDomainApprovalRequired {
                        approval_id,
                        subagent_session_id,
                        browser_session_id,
                        origin,
                        host,
                        is_loopback,
                        display_warning,
                    }) => {
                        let thread_clone = target_thread_id.clone();
                        let need_seed = !activity_topic_created;
                        let tid = activity_topic_id.clone();
                        let ttitle = activity_topic_title.clone();
                        let tprompt = activity_prompt_preview.clone();
                        let host_summary = if is_zh {
                            format!("等待允许访问域名：{host}")
                        } else {
                            format!("Awaiting approval to open {host}")
                        };
                        let ts_ms = chrono::Utc::now().timestamp_millis();
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) || !is_current_turn() {
                                return;
                            }
                            if bot_user_id > 0 {
                                let store = shell.ensure_fabushi_harness().activity_store();
                                let _ = store.upsert_topic(UpsertBotActivityTopicInput {
                                    topic_id: tid.clone(),
                                    bot_id: bot_user_id.to_string(),
                                    kind: BotActivityKind::Checkpoint,
                                    title: ttitle,
                                    summary: host_summary.clone(),
                                    status: BotActivityStatus::Paused,
                                    is_scheduled: false,
                                    source_ref: Some(tid.clone()),
                                    created_at_ms: Some(activity_topic_started_ms),
                                    updated_at_ms: Some(ts_ms),
                                });
                                if need_seed {
                                    let _ = store.record(RecordBotActivityInput {
                                        bot_id: bot_user_id.to_string(),
                                        kind: BotActivityKind::Chat,
                                        title: if is_zh {
                                            "任务已发起".to_string()
                                        } else {
                                            "Task initiated".to_string()
                                        },
                                        detail: tprompt,
                                        status: BotActivityStatus::Completed,
                                        source_ref: Some(tid.clone()),
                                        topic_id: Some(tid.clone()),
                                        created_at_ms: Some(activity_topic_started_ms),
                                    });
                                }
                                let _ = store.record(RecordBotActivityInput {
                                    bot_id: bot_user_id.to_string(),
                                    kind: BotActivityKind::Checkpoint,
                                    title: if is_zh {
                                        "需要确认浏览器访问权限".to_string()
                                    } else {
                                        "Browser domain approval required".to_string()
                                    },
                                    detail: host_summary,
                                    status: BotActivityStatus::Paused,
                                    source_ref: Some("browser_domain_approval".to_string()),
                                    topic_id: Some(tid),
                                    created_at_ms: Some(ts_ms),
                                });
                                if shell
                                    .active_fabushi_bot_for_fusion(cx)
                                    .is_some_and(|fab| fab.bot_user_id == bot_user_id)
                                {
                                    shell.refresh_active_bot_fusion_snapshot(cx);
                                }
                            }
                            shell.handle_browser_domain_approval_requested_in_thread(
                                Some(chat_id),
                                thread_clone,
                                approval_id,
                                subagent_session_id,
                                browser_session_id,
                                origin,
                                host,
                                is_loopback,
                                display_warning,
                                cx,
                            );
                        });
                        if bot_user_id > 0 {
                            activity_topic_created = true;
                        }
                    }
                    Ok(HermesEvent::BrowserTakeoverRequired {
                        subagent_session_id,
                        browser_session_id,
                        reason,
                    }) => {
                        let thread_clone = target_thread_id.clone();
                        let need_seed = !activity_topic_created;
                        let tid = activity_topic_id.clone();
                        let ttitle = activity_topic_title.clone();
                        let tprompt = activity_prompt_preview.clone();
                        let raw_reason = match &reason {
                            bot_browser::TakeoverReason::DomainApproval { host, .. } => {
                                if is_zh {
                                    format!("等待批准访问站点 {host}")
                                } else {
                                    format!("Awaiting approval to visit {host}")
                                }
                            }
                            bot_browser::TakeoverReason::Login { origin, .. } => {
                                if is_zh {
                                    format!("需要人工登录或认证 ({origin})")
                                } else {
                                    format!("Human sign-in required ({origin})")
                                }
                            }
                            bot_browser::TakeoverReason::Payment { origin, .. } => {
                                if is_zh {
                                    format!("需要人工确认支付页面 ({origin})")
                                } else {
                                    format!("Human confirmation required on payment page ({origin})")
                                }
                            }
                            bot_browser::TakeoverReason::Captcha { origin, .. } => {
                                if is_zh {
                                    format!("需要人工完成人机验证 ({origin})")
                                } else {
                                    format!("Human verification challenge required ({origin})")
                                }
                            }
                            bot_browser::TakeoverReason::SensitiveAction {
                                origin,
                                description,
                            } => {
                                if description.trim().is_empty() {
                                    if is_zh {
                                        format!("需要人工确认敏感操作 ({origin})")
                                    } else {
                                        format!("Human confirmation required ({origin})")
                                    }
                                } else {
                                    description.clone()
                                }
                            }
                            bot_browser::TakeoverReason::UserAssist {
                                origin,
                                description,
                            } => {
                                if description.trim().is_empty() {
                                    if is_zh {
                                        format!("助手请求协助操作 ({origin})")
                                    } else {
                                        format!("Assistant requested help ({origin})")
                                    }
                                } else {
                                    description.clone()
                                }
                            }
                        };
                        let reason_summary = summarize_activity_text(&raw_reason, 160);
                        let ts_ms = chrono::Utc::now().timestamp_millis();
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) || !is_current_turn() {
                                return;
                            }
                            if bot_user_id > 0 {
                                let store = shell.ensure_fabushi_harness().activity_store();
                                let _ = store.upsert_topic(UpsertBotActivityTopicInput {
                                    topic_id: tid.clone(),
                                    bot_id: bot_user_id.to_string(),
                                    kind: BotActivityKind::Checkpoint,
                                    title: ttitle,
                                    summary: reason_summary.clone(),
                                    status: BotActivityStatus::Paused,
                                    is_scheduled: false,
                                    source_ref: Some(tid.clone()),
                                    created_at_ms: Some(activity_topic_started_ms),
                                    updated_at_ms: Some(ts_ms),
                                });
                                if need_seed {
                                    let _ = store.record(RecordBotActivityInput {
                                        bot_id: bot_user_id.to_string(),
                                        kind: BotActivityKind::Chat,
                                        title: if is_zh {
                                            "任务已发起".to_string()
                                        } else {
                                            "Task initiated".to_string()
                                        },
                                        detail: tprompt,
                                        status: BotActivityStatus::Completed,
                                        source_ref: Some(tid.clone()),
                                        topic_id: Some(tid.clone()),
                                        created_at_ms: Some(activity_topic_started_ms),
                                    });
                                }
                                let _ = store.record(RecordBotActivityInput {
                                    bot_id: bot_user_id.to_string(),
                                    kind: BotActivityKind::Checkpoint,
                                    title: if is_zh {
                                        "需要人工接管浏览器".to_string()
                                    } else {
                                        "Human browser takeover required".to_string()
                                    },
                                    detail: reason_summary,
                                    status: BotActivityStatus::Paused,
                                    source_ref: Some("browser_takeover".to_string()),
                                    topic_id: Some(tid),
                                    created_at_ms: Some(ts_ms),
                                });
                                if shell
                                    .active_fabushi_bot_for_fusion(cx)
                                    .is_some_and(|fab| fab.bot_user_id == bot_user_id)
                                {
                                    shell.refresh_active_bot_fusion_snapshot(cx);
                                }
                            }
                            shell.handle_browser_structured_takeover_requested_in_thread(
                                Some(chat_id),
                                thread_clone,
                                subagent_session_id,
                                browser_session_id,
                                reason,
                                cx,
                            );
                        });
                        if bot_user_id > 0 {
                            activity_topic_created = true;
                        }
                    }
                    Ok(HermesEvent::ApprovalRequired {
                        approval_id,
                        session_id,
                        tool_name,
                        command,
                        risk_level,
                        reason,
                        ..
                    }) => {
                        let thread_clone = target_thread_id.clone();
                        let need_seed = !activity_topic_created;
                        let tid = activity_topic_id.clone();
                        let ttitle = activity_topic_title.clone();
                        let tprompt = activity_prompt_preview.clone();
                        let approval_detail = if !reason.trim().is_empty() {
                            summarize_activity_text(&reason, 160)
                        } else if !command.trim().is_empty() {
                            summarize_activity_text(&command, 160)
                        } else {
                            tool_name.clone()
                        };
                        let approval_tool_ref = tool_name.clone();
                        let ts_ms = chrono::Utc::now().timestamp_millis();
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) || !is_current_turn() {
                                return;
                            }
                            if bot_user_id > 0 {
                                let store = shell.ensure_fabushi_harness().activity_store();
                                let _ = store.upsert_topic(UpsertBotActivityTopicInput {
                                    topic_id: tid.clone(),
                                    bot_id: bot_user_id.to_string(),
                                    kind: BotActivityKind::Checkpoint,
                                    title: ttitle,
                                    summary: approval_detail.clone(),
                                    status: BotActivityStatus::Paused,
                                    is_scheduled: false,
                                    source_ref: Some(tid.clone()),
                                    created_at_ms: Some(activity_topic_started_ms),
                                    updated_at_ms: Some(ts_ms),
                                });
                                if need_seed {
                                    let _ = store.record(RecordBotActivityInput {
                                        bot_id: bot_user_id.to_string(),
                                        kind: BotActivityKind::Chat,
                                        title: if is_zh {
                                            "任务已发起".to_string()
                                        } else {
                                            "Task initiated".to_string()
                                        },
                                        detail: tprompt,
                                        status: BotActivityStatus::Completed,
                                        source_ref: Some(tid.clone()),
                                        topic_id: Some(tid.clone()),
                                        created_at_ms: Some(activity_topic_started_ms),
                                    });
                                }
                                let _ = store.record(RecordBotActivityInput {
                                    bot_id: bot_user_id.to_string(),
                                    kind: BotActivityKind::Checkpoint,
                                    title: if is_zh {
                                        format!(
                                            "等待审批：{}",
                                            humanize_tool_activity_title(
                                                &approval_tool_ref,
                                                Some(&approval_tool_ref),
                                                true
                                            )
                                        )
                                    } else {
                                        format!(
                                            "Approval needed: {}",
                                            humanize_tool_activity_title(
                                                &approval_tool_ref,
                                                Some(&approval_tool_ref),
                                                false
                                            )
                                        )
                                    },
                                    detail: approval_detail,
                                    status: BotActivityStatus::Paused,
                                    source_ref: Some(approval_tool_ref),
                                    topic_id: Some(tid),
                                    created_at_ms: Some(ts_ms),
                                });
                                if shell
                                    .active_fabushi_bot_for_fusion(cx)
                                    .is_some_and(|fab| fab.bot_user_id == bot_user_id)
                                {
                                    shell.refresh_active_bot_fusion_snapshot(cx);
                                }
                            }
                            shell.handle_local_tool_approval_required(
                                chat_id,
                                thread_clone,
                                bot_user_id,
                                approval_id,
                                session_id,
                                tool_name,
                                command,
                                risk_level,
                                reason,
                                cx,
                            );
                        });
                        if bot_user_id > 0 {
                            activity_topic_created = true;
                        }
                    }
                    Ok(HermesEvent::Error { message, .. }) | Err(message) => {
                        turn_finished = true;
                        {
                            let mut guard = active_turns_arc.lock();
                            if guard
                                .get(&turn_key)
                                .is_some_and(|(seq, _)| *seq == turn_seq)
                            {
                                guard.remove(&turn_key);
                            }
                        }
                        {
                            let mut tguard = active_turn_topics_arc.lock();
                            if tguard
                                .get(&turn_key)
                                .is_some_and(|(seq, _, _)| *seq == turn_seq)
                            {
                                tguard.remove(&turn_key);
                            }
                        }
                        if !is_current_turn() {
                            if activity_topic_created && bot_user_id > 0 {
                                let orphan_tid = activity_topic_id.clone();
                                let orphan_bid = bot_user_id.to_string();
                                let _ = weak.update(app, |shell, cx| {
                                    if fence.is_valid(shell) {
                                        shell.finalize_activity_topic_if_orphaned(
                                            &orphan_bid,
                                            &orphan_tid,
                                            BotActivityStatus::Completed,
                                            None,
                                            cx,
                                        );
                                    }
                                });
                            }
                            break;
                        }
                        let partial_stream_bubble = active_text_stream_nonce.take().and_then(|prev_nonce| {
                            let trimmed = active_text_accumulated.trim().to_string();
                            (!trimmed.is_empty()).then_some((prev_nonce, trimmed))
                        });
                        let partial_for_archive = if !is_side_chat_turn {
                            partial_stream_bubble.clone()
                        } else {
                            None
                        };
                        let name = bot_name_ui.clone();
                        let init = bot_initials.clone();
                        let err_ts_ms = chrono::Utc::now().timestamp_millis();
                        let ts = format_authoritative_timestamp(Some(err_ts_ms));
                        let err_topic_payload = (bot_user_id > 0
                            && (activity_topic_created || !activity_prompt_raw.trim().is_empty()))
                        .then(|| {
                            (
                                !activity_topic_created,
                                activity_topic_id.clone(),
                                activity_topic_title.clone(),
                                activity_prompt_preview.clone(),
                                summarize_activity_text(&message, 180),
                            )
                        });
                        let mut finalized_partial_for_archive = false;
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) || !is_current_turn() {
                                return;
                            }
                            if let Some((need_seed, tid, ttitle, tprompt, err_summary)) =
                                err_topic_payload
                            {
                                let store = shell.ensure_fabushi_harness().activity_store();
                                let _ = store.upsert_topic(UpsertBotActivityTopicInput {
                                    topic_id: tid.clone(),
                                    bot_id: bot_user_id.to_string(),
                                    kind: BotActivityKind::Chat,
                                    title: ttitle,
                                    summary: err_summary.clone(),
                                    status: BotActivityStatus::Failed,
                                    is_scheduled: false,
                                    source_ref: Some(tid.clone()),
                                    created_at_ms: Some(activity_topic_started_ms),
                                    updated_at_ms: Some(err_ts_ms),
                                });
                                if need_seed {
                                    let _ = store.record(RecordBotActivityInput {
                                        bot_id: bot_user_id.to_string(),
                                        kind: BotActivityKind::Chat,
                                        title: if is_zh {
                                            "任务已发起".to_string()
                                        } else {
                                            "Task initiated".to_string()
                                        },
                                        detail: tprompt,
                                        status: BotActivityStatus::Completed,
                                        source_ref: Some(tid.clone()),
                                        topic_id: Some(tid.clone()),
                                        created_at_ms: Some(activity_topic_started_ms),
                                    });
                                }
                                let _ = store.record(RecordBotActivityInput {
                                    bot_id: bot_user_id.to_string(),
                                    kind: BotActivityKind::Chat,
                                    title: if is_zh {
                                        "执行遇到错误".to_string()
                                    } else {
                                        "Execution failed".to_string()
                                    },
                                    detail: err_summary,
                                    status: BotActivityStatus::Failed,
                                    source_ref: Some(tid.clone()),
                                    topic_id: Some(tid),
                                    created_at_ms: Some(err_ts_ms),
                                });
                                if shell
                                    .active_fabushi_bot_for_fusion(cx)
                                    .is_some_and(|fab| fab.bot_user_id == bot_user_id)
                                {
                                    shell.refresh_active_bot_fusion_snapshot(cx);
                                }
                            }
                            shell.prune_resolved_local_tool_approvals_for_chat(chat_id, cx);
                            let (collapsed_plan_ids, viewing_target, finalized_partial) =
                                shell.stage.update(cx, |st, st_cx| {
                                    let mut changed = false;
                                    let mut finalized_partial = false;
                                    if let Some((prev_nonce, prev_txt)) = partial_stream_bubble {
                                        if st.has_message_in_thread(
                                            chat_id,
                                            target_thread_id.as_deref(),
                                            prev_nonce,
                                        ) {
                                            st.finalize_streaming_bot_message_in_thread(
                                                chat_id,
                                                target_thread_id.as_deref(),
                                                prev_nonce,
                                                sender_uid,
                                                &name,
                                                &init,
                                                bot_color,
                                                &ts,
                                                prev_txt,
                                            );
                                            changed = true;
                                            finalized_partial = true;
                                        }
                                    }
                                    let collapsed = st
                                        .collapse_agent_plan_cards_in_thread_returning_ids(
                                            chat_id,
                                            target_thread_id.as_deref(),
                                            None,
                                        );
                                    let viewing = st
                                        .is_viewing_thread(chat_id, target_thread_id.as_deref());
                                    if viewing {
                                        st.flush_streaming_reveal();
                                        st.set_live_agent_steps(Vec::new());
                                        changed = true;
                                    } else if !collapsed.is_empty() {
                                        changed = true;
                                    }
                                    if changed {
                                        st_cx.notify();
                                    }
                                    (collapsed, viewing, finalized_partial)
                                });
                            finalized_partial_for_archive = finalized_partial;
                            if let Some(ref tid) = target_thread_id {
                                shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                            } else {
                                for plan_id in collapsed_plan_ids {
                                    shell.persist_local_chat_message_from_stage(
                                        chat_id, plan_id, cx,
                                    );
                                }
                            }
                            shell.complete_browser_subagent_activity_cards_for_chat(chat_id, cx);
                            if viewing_target {
                                shell.composer.update(cx, |c, ccx| {
                                    c.set_agent_busy(false);
                                    ccx.notify();
                                });
                            }
                            shell.apply_local_fabushi_turn_error_to_shell_in_thread(
                                chat_id,
                                target_thread_id.as_deref(),
                                bot_user_id,
                                &name,
                                &message,
                                cx,
                            );
                            shell.mirror_point_and_chat_turn_error(
                                chat_id,
                                Some(turn_seq),
                                &message,
                                false,
                            );
                            cx.notify();
                        });
                        if finalized_partial_for_archive && !is_side_chat_turn && is_current_turn() {
                            if let Some((prev_nonce, prev_txt)) = partial_for_archive {
                                let commit_ticket = chat_commit_chain.enqueue(chat_id);
                                spawn_archive_bubble(
                                    prev_nonce,
                                    prev_txt,
                                    commit_ticket,
                                    weak.clone(),
                                    app,
                                    fence.clone(),
                                    runtime.clone(),
                                    remapped_nonces.clone(),
                                );
                            }
                        }
                        break;
                    }
                    Ok(_) => {}
                }
            }

            // Defensive cleanup if the stream dropped without Done or Error.
            // Skip UI resets if a newer turn already superseded this `turn_seq` on `turn_key`.
            if !turn_finished {
                {
                    let mut guard = active_turns_arc.lock();
                    if guard
                        .get(&turn_key)
                        .is_some_and(|(seq, _)| *seq == turn_seq)
                    {
                        guard.remove(&turn_key);
                    }
                }
                {
                    let mut tguard = active_turn_topics_arc.lock();
                    if tguard
                        .get(&turn_key)
                        .is_some_and(|(seq, _, _)| *seq == turn_seq)
                    {
                        tguard.remove(&turn_key);
                    }
                }
                if !is_current_turn() {
                    if activity_topic_created && bot_user_id > 0 {
                        let orphan_tid = activity_topic_id.clone();
                        let orphan_bid = bot_user_id.to_string();
                        let _ = weak.update(app, |shell, cx| {
                            if fence.is_valid(shell) {
                                shell.finalize_activity_topic_if_orphaned(
                                    &orphan_bid,
                                    &orphan_tid,
                                    BotActivityStatus::Completed,
                                    None,
                                    cx,
                                );
                            }
                        });
                    }
                    return;
                }
                let partial_stream_bubble = active_text_stream_nonce.take().and_then(|prev_nonce| {
                    let trimmed = active_text_accumulated.trim().to_string();
                    (!trimmed.is_empty()).then_some((prev_nonce, trimmed))
                });
                let partial_for_archive = if !is_side_chat_turn {
                    partial_stream_bubble.clone()
                } else {
                    None
                };
                let name = bot_name_ui.clone();
                let init = bot_initials.clone();
                let ts = format_authoritative_timestamp(Some(
                    chrono::Utc::now().timestamp_millis(),
                ));
                let drop_orphan_topic = (activity_topic_created && bot_user_id > 0)
                    .then(|| (bot_user_id.to_string(), activity_topic_id.clone()));
                let mut finalized_partial_for_archive = false;
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    if let Some((ref orphan_bid, ref orphan_tid)) = drop_orphan_topic {
                        shell.finalize_activity_topic_if_orphaned(
                            orphan_bid,
                            orphan_tid,
                            BotActivityStatus::Completed,
                            None,
                            cx,
                        );
                    }
                    if !is_current_turn() {
                        return;
                    }
                    if !is_side_chat_turn {
                        shell.sidebar.update(cx, |sb, sb_cx| {
                            sb.set_typing(chat_id, None);
                            sb.set_bot_execution_state(chat_id, "idle");
                            sb_cx.notify();
                        });
                    }
                    let (collapsed_plan_ids, viewing_target, finalized_partial) =
                        shell.stage.update(cx, |st, st_cx| {
                            let mut changed = false;
                            let mut finalized_partial = false;
                            if let Some((prev_nonce, prev_txt)) = partial_stream_bubble {
                                if st.has_message_in_thread(
                                    chat_id,
                                    target_thread_id.as_deref(),
                                    prev_nonce,
                                ) {
                                    st.finalize_streaming_bot_message_in_thread(
                                        chat_id,
                                        target_thread_id.as_deref(),
                                        prev_nonce,
                                        sender_uid,
                                        &name,
                                        &init,
                                        bot_color,
                                        &ts,
                                        prev_txt,
                                    );
                                    changed = true;
                                    finalized_partial = true;
                                }
                            }
                            let collapsed = st.collapse_agent_plan_cards_in_thread_returning_ids(
                                chat_id,
                                target_thread_id.as_deref(),
                                None,
                            );
                            let viewing =
                                st.is_viewing_thread(chat_id, target_thread_id.as_deref());
                            if viewing {
                                st.set_live_agent_steps(Vec::new());
                                st.set_bot_activity("idle", None);
                                st.flush_streaming_reveal();
                                changed = true;
                            } else if !collapsed.is_empty() {
                                changed = true;
                            }
                            if changed {
                                st_cx.notify();
                            }
                            (collapsed, viewing, finalized_partial)
                        });
                    finalized_partial_for_archive = finalized_partial;
                    if let Some(ref tid) = target_thread_id {
                        shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                    } else {
                        for plan_id in collapsed_plan_ids {
                            shell.persist_local_chat_message_from_stage(chat_id, plan_id, cx);
                        }
                    }
                    shell.complete_browser_subagent_activity_cards_for_chat(chat_id, cx);
                    shell.mirror_point_and_chat_turn_stopped(chat_id, turn_seq);
                    if viewing_target {
                        shell.composer.update(cx, |c, ccx| {
                            c.set_agent_busy(false);
                            ccx.notify();
                        });
                    }
                    if let Some(resume) = shell
                        .bot_browser
                        .pending_takeover_resumes
                        .remove(&turn_key)
                    {
                        shell.spawn_local_fabushi_turn_in_thread(
                            chat_id,
                            turn_key.1.clone(),
                            resume.target,
                            resume.hermes_session_id,
                            resume.prompt,
                            cx,
                        );
                    }
                });
                if finalized_partial_for_archive && !is_side_chat_turn && is_current_turn() {
                    if let Some((prev_nonce, prev_txt)) = partial_for_archive {
                        let commit_ticket = chat_commit_chain.enqueue(chat_id);
                        spawn_archive_bubble(
                            prev_nonce,
                            prev_txt,
                            commit_ticket,
                            weak.clone(),
                            app,
                            fence.clone(),
                            runtime.clone(),
                            remapped_nonces.clone(),
                        );
                    }
                }
            }
        })
        .detach();
        Some(turn_seq)
    }

    /// Resolves the local Hermes engine, session ID, model override, and system persona
    /// associated with a 1:1 local Fabushi Bot chat for OpenBot-aligned context inspection
    /// and manual compaction.
    fn resolve_local_context_binding(
        &self,
        chat_id: u64,
        cx: &App,
    ) -> Option<(
        Arc<fabushi_agent::hermes::HermesEngine>,
        String,
        Option<String>,
        i64,
        String,
        Option<String>,
        Option<String>,
    )> {
        let host = self.bot_browser.local_fabushi.clone()?;
        let target = self.resolve_fabushi_bot_target(chat_id, cx)?;
        let bot_user_id = target.bot_user_id;
        let engine = if bot_user_id != OFFICIAL_DEFAULT_BOT_USER_ID {
            host.engine_for_bot(Some(bot_user_id))
        } else {
            host.core_engine()
        };
        let (active_thread_id, is_draft_side_chat, stage_model) = {
            let st_r = self.stage.read(cx);
            if st_r.active_chat_id == Some(chat_id) {
                let raw = st_r.active_model_label.trim();
                let sm = (!raw.is_empty()
                    && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(raw))
                .then(|| raw.to_string());
                (st_r.active_thread_id.clone(), st_r.draft_side_chat, sm)
            } else {
                (None, false, None)
            }
        };
        if is_draft_side_chat {
            return None;
        }
        let session_id =
            local_fabushi_session_id(chat_id, bot_user_id, active_thread_id.as_deref());
        let user_id = self.session_sync.user_id.map(|u| u.to_string());
        let explicit_profile_model = self
            .computers
            .bot_profiles
            .get(&(bot_user_id.max(0) as u64))
            .map(|p| p.preferred_model.trim().to_string())
            .filter(|m| {
                !m.is_empty()
                    && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(m)
            });
        let model_override = target
            .provision_spec
            .as_ref()
            .and_then(|s| s.preferred_model.clone())
            .or(explicit_profile_model)
            .or(stage_model)
            .map(|m| m.trim().to_string())
            .filter(|m| {
                !m.is_empty()
                    && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(m)
            });
        let (system_prompt, _) =
            host.build_turn_system_prompt(bot_user_id, chat_id as i64, "", &[], &[]);
        let persona_override = (!system_prompt.trim().is_empty()).then_some(system_prompt);
        Some((
            engine,
            session_id,
            user_id,
            bot_user_id,
            target.display_name,
            model_override,
            persona_override,
        ))
    }

    /// Inspects and syncs OpenBot-aligned context utilization state for `chat_id` into both
    /// `ConversationStage` and `CanonicalComposer` (hiding the meter on human DMs & groups).
    pub fn refresh_chat_context_usage(&mut self, chat_id: u64, cx: &mut Context<Self>) {
        let (
            is_active_chat,
            is_side_chat_view,
            is_bot_chat,
            fallback_model,
            fallback_est_tokens,
            prev_vm,
        ) = {
            let st_r = self.stage.read(cx);
            let is_active = st_r.active_chat_id == Some(chat_id);
            let is_side = is_active && (st_r.draft_side_chat || st_r.active_thread_id.is_some());
            let rich = self.session_sync.rich_chats_by_id.get(&chat_id);
            let is_group = if is_active {
                st_r.is_group_chat
            } else {
                rich.is_some_and(|rc| {
                    rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3)
                })
            };
            let is_bot = !is_group
                && (self.resolve_fabushi_bot_target(chat_id, cx).is_some()
                    || (is_active && (st_r.is_bot_chat || st_r.active_fabushi_bot.is_some()))
                    || rich.is_some_and(|rc| rc.is_bot));
            let model = if is_active && !st_r.active_model_label.trim().is_empty() {
                st_r.active_model_label.clone()
            } else {
                st_r.settings_default_model.clone()
            };
            let msgs = if is_active && st_r.draft_side_chat {
                None
            } else if is_active {
                Some(st_r.messages.as_slice())
            } else {
                st_r.chat_histories.get(&chat_id).map(|v| v.as_slice())
            };
            let est_tokens: usize = msgs
                .map(|list| {
                    list.iter()
                        .map(|m| match &m.content {
                            MessageContent::Text { text, .. } => {
                                fabushi_agent::hermes::context::estimate_tokens(text) + 4
                            }
                            MessageContent::Media { caption, .. }
                            | MessageContent::Album { caption, .. } => caption
                                .as_deref()
                                .map(fabushi_agent::hermes::context::estimate_tokens)
                                .unwrap_or(16),
                            _ => 0,
                        })
                        .sum()
                })
                .unwrap_or(0);
            let prev = if is_side {
                None
            } else {
                st_r.context_usage_by_chat.get(&chat_id).cloned()
            };
            (is_active, is_side, is_bot, model, est_tokens, prev)
        };

        if !is_bot_chat {
            self.stage.update(cx, |st, st_cx| {
                st.set_context_usage_for_chat(chat_id, None);
                if st.active_chat_id == Some(chat_id) {
                    st_cx.notify();
                }
            });
            if is_active_chat {
                self.composer.update(cx, |c, ccx| {
                    c.set_context_usage(None, false);
                    ccx.notify();
                });
            }
            return;
        }

        let mut vm = if let Some((
            engine,
            session_id,
            user_id,
            bot_user_id,
            bot_display_name,
            model_override,
            persona_override,
        )) = self.resolve_local_context_binding(chat_id, cx)
        {
            let bot_id_str = bot_user_id.to_string();
            let state = engine.inspect_session_context(
                &session_id,
                user_id.as_deref(),
                Some(chat_id as i64),
                Some(bot_id_str.as_str()),
                Some(bot_display_name.as_str()),
                model_override.as_deref(),
                persona_override.as_deref(),
            );
            crate::views::openbot::ContextUsageViewModel::from_session_state(&state)
        } else {
            let window =
                fabushi_agent::resolve_model_context_window("", &fallback_model, None) as u64;
            let used = fallback_est_tokens as u64;
            crate::views::openbot::ContextUsageViewModel {
                used_tokens: used,
                window_tokens: window.max(1),
                auto_compact_at: Some(fabushi_agent::CONTEXT_COMPACTION_THRESHOLD),
                estimated: true,
                model: fallback_model,
                ..Default::default()
            }
        };

        // Preserve any active in-flight compaction status or recent 2s green completion banner
        // when inspecting static state mid-compaction.
        if let Some(prev) = prev_vm {
            let vm_finished_prev = matches!(
                vm.compaction_status,
                Some(
                    fabushi_agent::ContextCompactionStatus::Completed
                        | fabushi_agent::ContextCompactionStatus::Failed
                )
            ) && (vm.compaction_id == prev.compaction_id
                || vm.compaction_started_at_ms >= prev.compaction_started_at_ms);
            if prev.compacting && !vm_finished_prev {
                vm.compacting = true;
                vm.compaction_id = prev.compaction_id;
                vm.compaction_status = prev.compaction_status;
                vm.compaction_reason = prev.compaction_reason;
                vm.compaction_started_at_ms = prev.compaction_started_at_ms;
                vm.compaction_finished_at_ms = None;
                vm.compaction_expected_ms = prev.compaction_expected_ms;
            } else if vm.compaction_status.is_none() && prev.compaction_status.is_some() {
                vm.compaction_id = prev.compaction_id;
                vm.compaction_status = prev.compaction_status;
                vm.compaction_reason = prev.compaction_reason;
                vm.compaction_started_at_ms = prev.compaction_started_at_ms;
                vm.compaction_finished_at_ms = prev.compaction_finished_at_ms;
                vm.compaction_expected_ms = prev.compaction_expected_ms;
                vm.last_compaction = prev.last_compaction;
            } else if vm.compaction_id == prev.compaction_id
                && prev.compaction_finished_at_ms.is_some()
            {
                vm.compaction_finished_at_ms = prev.compaction_finished_at_ms;
            }
        }

        let pop_open = self.stage.update(cx, |st, st_cx| {
            if is_side_chat_view {
                if st.active_chat_id == Some(chat_id) {
                    st.context_usage = Some(vm.clone());
                    st_cx.notify();
                }
            } else {
                st.context_usage_by_chat.insert(chat_id, vm.clone());
                if st.is_viewing_main_chat(chat_id) {
                    st.context_usage = Some(vm.clone());
                    st_cx.notify();
                }
            }
            st.context_popover_open
        });
        if is_active_chat {
            self.composer.update(cx, |c, ccx| {
                c.set_context_usage(Some(vm), pop_open);
                ccx.notify();
            });
        }
    }

    /// Triggers manual context compaction (`立即压缩` / `Compact now`) from the OpenBot context popover.
    pub fn trigger_manual_context_compaction(&mut self, cx: &mut Context<Self>) {
        let (chat_id, target_thread_id, is_draft_side_chat) = {
            let st = self.stage.read(cx);
            let Some(cid) = st.active_chat_id else {
                return;
            };
            (cid, st.active_thread_id.clone(), st.draft_side_chat)
        };
        if is_draft_side_chat {
            return;
        }
        let is_side_chat = target_thread_id.is_some();
        let lang = self.active_lang_id().to_string();
        let is_busy = self.stage.read(cx).bot_activity_state != "idle"
            || self.composer.read(cx).is_agent_busy;
        if is_busy {
            let err = tr_str(
                &lang,
                "请等待当前回复完成后再压缩上下文。",
                "Wait for the current turn to finish before compacting.",
            )
            .to_string();
            self.stage.update(cx, |st, st_cx| {
                st.set_context_manual_error_for_chat(chat_id, Some(err));
                st_cx.notify();
            });
            return;
        }
        if self
            .stage
            .read(cx)
            .context_usage
            .as_ref()
            .is_some_and(|u| u.compacting)
        {
            return;
        }

        let Some((
            engine,
            session_id,
            user_id,
            bot_user_id,
            bot_display_name,
            model_override,
            persona_override,
        )) = self.resolve_local_context_binding(chat_id, cx)
        else {
            let err = tr_str(
                &lang,
                "当前为远端机器人会话，请发送 /compact 请求服务端压缩。",
                "This is a remote bot chat — send /compact to compact on the server.",
            )
            .to_string();
            self.stage.update(cx, |st, st_cx| {
                st.set_context_manual_error_for_chat(chat_id, Some(err));
                st_cx.notify();
            });
            return;
        };

        let Some(fence) = self.capture_client_fence() else {
            return;
        };

        let provisional_id = format!("cmp-{}", self.client.next_client_nonce());
        let started_ms_i64 = chrono::Utc::now().timestamp_millis();
        let before_tokens = self
            .stage
            .read(cx)
            .context_usage
            .as_ref()
            .map(|u| u.used_tokens)
            .filter(|&t| t > 0);
        let running_snap = fabushi_agent::ContextCompactionSnapshot {
            id: provisional_id.clone(),
            started_at_ms: started_ms_i64,
            status: fabushi_agent::ContextCompactionStatus::Running,
            before_tokens,
            after_tokens: None,
            expected_ms: Some(6_000),
            reason: Some(fabushi_agent::ContextCompactionReason::Manual),
            summarized_messages: None,
            error_message: None,
        };
        let running_marker =
            crate::views::openbot::ContextCompactionMarkerModel::from_snapshot(&running_snap);
        let ts = format_authoritative_timestamp(Some(started_ms_i64));

        let updated_vm = self.stage.update(cx, |st, st_cx| {
            st.context_popover_open = false;
            st.set_context_manual_error_for_chat(chat_id, None);
            if !is_side_chat {
                st.apply_compaction_snapshot_for_chat(chat_id, &running_snap);
            } else if let Some(ref mut u) = st.context_usage {
                u.apply_compaction_snapshot(&running_snap);
            }
            let _ = st.upsert_context_compaction_marker_in_thread(
                chat_id,
                target_thread_id.as_deref(),
                running_marker,
                &ts,
            );
            if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                st.start_compaction_ticker(st_cx);
            }
            st_cx.notify();
            st.context_usage.clone()
        });
        self.composer.update(cx, |c, ccx| {
            c.set_context_usage(updated_vm, false);
            c.start_compaction_animation(ccx);
            ccx.notify();
        });

        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<
            Result<fabushi_agent::SessionContextState, String>,
        >();
        let runtime = self.client.runtime().clone();
        let bot_id_str = bot_user_id.to_string();
        runtime.spawn(async move {
            let res = engine
                .compact_session_async(
                    &session_id,
                    user_id.as_deref(),
                    Some(chat_id as i64),
                    Some(bot_id_str.as_str()),
                    Some(bot_display_name.as_str()),
                    model_override.as_deref(),
                    persona_override.as_deref(),
                    None,
                    fabushi_agent::ContextCompactionReason::Manual,
                )
                .await
                .map_err(|e| e.to_string());
            let _ = done_tx.send(res);
        });

        let lang_bg = lang.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let Ok(result) = done_rx.await else {
                return;
            };
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let finished_ms_i64 = chrono::Utc::now().timestamp_millis();
            let finished_ms = finished_ms_i64.max(0) as u64;
            let finish_ts = format_authoritative_timestamp(Some(finished_ms_i64));
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match result {
                    Ok(state) => {
                        let mut vm =
                            crate::views::openbot::ContextUsageViewModel::from_session_state(
                                &state,
                            );
                        vm.compaction_id = Some(provisional_id.clone());
                        vm.compaction_finished_at_ms = Some(finished_ms);
                        let mut final_marker = state
                            .compaction
                            .as_ref()
                            .map(crate::views::openbot::ContextCompactionMarkerModel::from_snapshot)
                            .unwrap_or_else(|| {
                                crate::views::openbot::ContextCompactionMarkerModel {
                                    compaction_id: provisional_id.clone(),
                                    status: fabushi_agent::ContextCompactionStatus::Completed,
                                    before_tokens,
                                    after_tokens: Some(vm.used_tokens),
                                    reason: Some(
                                        fabushi_agent::ContextCompactionReason::Manual,
                                    ),
                                }
                            });
                        final_marker.compaction_id = provisional_id.clone();

                        let (is_active, final_marker_id) = shell.stage.update(cx, |st, st_cx| {
                            let viewing =
                                st.is_viewing_thread(chat_id, target_thread_id.as_deref());
                            if !is_side_chat {
                                st.context_usage_by_chat.insert(chat_id, vm.clone());
                            }
                            if viewing {
                                st.context_usage = Some(vm.clone());
                            }
                            let mid = st.upsert_context_compaction_marker_in_thread(
                                chat_id,
                                target_thread_id.as_deref(),
                                final_marker,
                                &finish_ts,
                            );
                            if viewing {
                                st_cx.notify();
                            }
                            (viewing, mid)
                        });
                        if let Some(ref tid) = target_thread_id {
                            shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                        } else {
                            shell.persist_local_chat_message_from_stage(
                                chat_id,
                                final_marker_id,
                                cx,
                            );
                        }
                        if is_active {
                            let pop_open = shell.stage.read(cx).context_popover_open;
                            shell.composer.update(cx, |c, ccx| {
                                c.set_context_usage(Some(vm), pop_open);
                                c.start_compaction_animation(ccx);
                                ccx.notify();
                            });
                        }
                    }
                    Err(err_msg) => {
                        let lower = err_msg.to_ascii_lowercase();
                        let too_short = lower.contains("already compact")
                            || lower.contains("nothing to compact")
                            || lower.contains("too few");
                        if too_short {
                            let (removed_ids, viewing) = shell.stage.update(cx, |st, st_cx| {
                                let ids = st.remove_context_compaction_marker_in_thread(
                                    chat_id,
                                    target_thread_id.as_deref(),
                                    &provisional_id,
                                );
                                if !is_side_chat {
                                    if let Some(u) = st.context_usage_by_chat.get_mut(&chat_id) {
                                        u.compacting = false;
                                        u.compaction_status = None;
                                        u.compaction_id = None;
                                        u.compaction_finished_at_ms = None;
                                    }
                                }
                                let viewing =
                                    st.is_viewing_thread(chat_id, target_thread_id.as_deref());
                                if viewing {
                                    if let Some(ref mut u) = st.context_usage {
                                        u.compacting = false;
                                        u.compaction_status = None;
                                        u.compaction_id = None;
                                        u.compaction_finished_at_ms = None;
                                    }
                                    st.context_popover_open = true;
                                }
                                st_cx.notify();
                                (ids, viewing)
                            });
                            if let Some(ref tid) = target_thread_id {
                                shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                            } else if !removed_ids.is_empty() {
                                shell
                                    .client
                                    .local_store
                                    .delete_local_chat_messages(chat_id, &removed_ids);
                            }
                            if viewing {
                                shell.refresh_chat_context_usage(chat_id, cx);
                                let friendly = tr_str(
                                    &lang_bg,
                                    "当前对话较短，暂无需压缩。",
                                    "Conversation is already short enough to keep in full.",
                                )
                                .to_string();
                                shell.stage.update(cx, |st, st_cx| {
                                    st.set_context_manual_error_for_chat(chat_id, Some(friendly));
                                    st_cx.notify();
                                });
                            }
                        } else {
                            let failed_snap = fabushi_agent::ContextCompactionSnapshot {
                                id: provisional_id.clone(),
                                started_at_ms: started_ms_i64,
                                status: fabushi_agent::ContextCompactionStatus::Failed,
                                before_tokens,
                                after_tokens: None,
                                expected_ms: Some(6_000),
                                reason: Some(fabushi_agent::ContextCompactionReason::Manual),
                                summarized_messages: None,
                                error_message: Some(err_msg.clone()),
                            };
                            let fail_marker =
                                crate::views::openbot::ContextCompactionMarkerModel::from_snapshot(
                                    &failed_snap,
                                );
                            let (updated_vm, fail_marker_id) =
                                shell.stage.update(cx, |st, st_cx| {
                                    let viewing =
                                        st.is_viewing_thread(chat_id, target_thread_id.as_deref());
                                    if !is_side_chat {
                                        let saved_active = st.context_usage.clone();
                                        st.apply_compaction_snapshot_for_chat(
                                            chat_id,
                                            &failed_snap,
                                        );
                                        if !viewing {
                                            st.context_usage = saved_active;
                                        }
                                    } else if viewing {
                                        if let Some(ref mut u) = st.context_usage {
                                            u.apply_compaction_snapshot(&failed_snap);
                                        }
                                    }
                                    let mid = st.upsert_context_compaction_marker_in_thread(
                                        chat_id,
                                        target_thread_id.as_deref(),
                                        fail_marker,
                                        &finish_ts,
                                    );
                                    let vm = if viewing {
                                        st_cx.notify();
                                        st.context_usage.clone()
                                    } else {
                                        None
                                    };
                                    (vm, mid)
                                });
                            if let Some(ref tid) = target_thread_id {
                                shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                            } else {
                                shell.persist_local_chat_message_from_stage(
                                    chat_id,
                                    fail_marker_id,
                                    cx,
                                );
                            }
                            if let Some(vm) = updated_vm {
                                let pop_open = shell.stage.read(cx).context_popover_open;
                                shell.composer.update(cx, |c, ccx| {
                                    c.set_context_usage(Some(vm), pop_open);
                                    ccx.notify();
                                });
                            }
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// Starts a fresh bot chat session (`新对话` / `New chat`) from the OpenBot context popover,
    /// resetting Hermes session context to 0% and inserting a clean timeline divider.
    pub fn start_fresh_bot_chat_session(&mut self, cx: &mut Context<Self>) {
        let (chat_id, target_thread_id, is_draft_side_chat) = {
            let st = self.stage.read(cx);
            let Some(cid) = st.active_chat_id else {
                return;
            };
            (cid, st.active_thread_id.clone(), st.draft_side_chat)
        };
        if is_draft_side_chat {
            self.stage.update(cx, |st, st_cx| {
                st.context_popover_open = false;
                st_cx.notify();
            });
            return;
        }
        let lang = self.active_lang_id().to_string();
        let is_busy = self.stage.read(cx).bot_activity_state != "idle"
            || self.composer.read(cx).is_agent_busy;
        if is_busy {
            self.show_chat_toast(
                chat_id,
                tr_str(
                    &lang,
                    "请先等待或停止当前回复后再开启新对话",
                    "Wait for or stop the active response before starting a new chat.",
                ),
                2400,
                cx,
            );
            return;
        }

        let Some((
            engine,
            session_id,
            user_id,
            bot_user_id,
            bot_display_name,
            model_override,
            persona_override,
        )) = self.resolve_local_context_binding(chat_id, cx)
        else {
            self.show_chat_toast(
                chat_id,
                tr_str(
                    &lang,
                    "当前为远端机器人会话，请发送 /new 开启新对话",
                    "Remote bot chat — send /new to start a fresh session.",
                ),
                2400,
                cx,
            );
            return;
        };

        let bot_id_str = bot_user_id.to_string();
        match engine.reset_session_context(
            &session_id,
            user_id.as_deref(),
            Some(chat_id as i64),
            Some(bot_id_str.as_str()),
            Some(bot_display_name.as_str()),
            model_override.as_deref(),
            persona_override.as_deref(),
        ) {
            Ok(state) => {
                let vm = crate::views::openbot::ContextUsageViewModel::from_session_state(&state);
                let local_id = self.bot_browser.next_ephemeral_local_msg_id();
                let ts =
                    format_authoritative_timestamp(Some(chrono::Utc::now().timestamp_millis()));
                let divider = MessageItemModel {
                    id: local_id,
                    sender_id: 0,
                    sender_name: "System".to_string(),
                    avatar_initials: "SY".to_string(),
                    avatar_color: 0x6B7280,
                    direction: MessageDirection::Incoming,
                    timestamp: ts,
                    delivery_status: DeliveryStatus::Read,
                    reply_to: None,
                    reactions: Vec::new(),
                    content: MessageContent::Service {
                        text: tr_str(
                            &lang,
                            "已开始新对话 · 上下文已重置",
                            "New chat · context reset",
                        )
                        .to_string(),
                        service_type: ServiceType::DateDivider,
                    },
                    bot_keyboard: None,
                    is_pinned: false,
                };
                self.stage.update(cx, |st, st_cx| {
                    st.context_popover_open = false;
                    if target_thread_id.is_some() {
                        st.context_usage = Some(vm.clone());
                    } else {
                        st.set_context_usage_for_chat(chat_id, Some(vm.clone()));
                    }
                    st.insert_local_message_in_thread(
                        chat_id,
                        target_thread_id.as_deref(),
                        divider,
                    );
                    st_cx.notify();
                });
                if let Some(ref tid) = target_thread_id {
                    self.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                } else {
                    self.persist_local_chat_message_from_stage(chat_id, local_id, cx);
                }
                self.composer.update(cx, |c, ccx| {
                    c.set_context_usage(Some(vm), false);
                    ccx.notify();
                });
                self.show_chat_toast(
                    chat_id,
                    tr_str(
                        &lang,
                        "已开启新对话，上下文已重置",
                        "Started a new chat — context reset",
                    ),
                    2000,
                    cx,
                );
            }
            Err(err) => {
                self.show_chat_toast(
                    chat_id,
                    format!(
                        "{}: {}",
                        tr_str(&lang, "重置上下文失败", "Failed to reset context"),
                        err
                    ),
                    2600,
                    cx,
                );
            }
        }
    }

    /// Strips ANSI CSI/OSC escape sequences (e.g. `\x1b[31m...\x1b[0m`) so terminal color
    /// codes never leak into inline chat error cards.
    fn strip_ansi_escape_codes(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let mut chars = input.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                match chars.peek().copied() {
                    Some('[') => {
                        chars.next();
                        while let Some(ch) = chars.next() {
                            if ('@'..='~').contains(&ch) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        chars.next();
                        while let Some(ch) = chars.next() {
                            if ch == '\x07' {
                                break;
                            }
                            if ch == '\x1b' && chars.peek() == Some(&'\\') {
                                chars.next();
                                break;
                            }
                        }
                    }
                    Some(_) => {
                        chars.next();
                    }
                    None => {}
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    /// Formats a local Fabushi turn failure into a structured in-chat error card, optional
    /// `hermes:open_ai_providers` inline button, and a concise single-line toast summary (`<= 80` chars).
    pub fn build_local_fabushi_error_card(
        err: &str,
        is_zh: bool,
        needs_provider_cta: bool,
    ) -> (String, Option<Vec<Vec<InlineKeyboardButton>>>, String) {
        let cleaned_ansi = Self::strip_ansi_escape_codes(err);
        let lower = cleaned_ansi.to_ascii_lowercase();
        let is_provider_request_marker = lower.contains("provider rate limited")
            || lower.contains("provider upstream http")
            || lower.contains("provider transport error")
            || lower.contains("provider authentication error")
            || lower.contains("provider protocol error")
            || lower.contains("all providers exhausted")
            || lower.contains("http 400")
            || lower.contains("http 401")
            || lower.contains("http 403")
            || lower.contains("request rejected")
            || lower.contains("authorization header")
            || lower.contains("x-api-key")
            || lower.contains("unauthorized")
            || lower.contains("forbidden")
            || lower.contains("invalid_request_error")
            || lower.contains("authentication_error")
            || lower.contains("status 400")
            || lower.contains("status 401")
            || lower.contains("status 403");
        let is_unconfigured_provider = needs_provider_cta
            || lower.contains("needs_provider_selection")
            || lower.contains("no ai subscription or provider configured")
            || lower.contains("no configured provider")
            || lower.contains("provider configuration error")
            || (lower.contains("missing api key") && !is_provider_request_marker)
            || cleaned_ansi.contains("未检测到已配置的 AI 订阅或模型供应商")
            || cleaned_ansi.contains("未配置可用的 AI 供应商");
        let is_provider_request_err = !is_unconfigured_provider
            && (lower.contains("provider_error")
                || lower.contains("providerrouter")
                || is_provider_request_marker);

        let mut trimmed = cleaned_ansi.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Internal error:")
            .or_else(|| trimmed.strip_prefix("internal error:"))
        {
            trimmed = rest.trim_start();
        }
        let stripped = trimmed
            .strip_prefix("PROVIDER_ERROR:")
            .or_else(|| trimmed.strip_prefix("provider_error:"))
            .unwrap_or(trimmed)
            .trim_start();
        let compact = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
        let detail: String = if compact.chars().count() > 2000 {
            let head: String = compact.chars().take(1999).collect();
            format!("{head}…")
        } else if compact.is_empty() {
            if is_zh {
                "未知执行错误，请稍后重试。".to_string()
            } else {
                "Unknown local execution error.".to_string()
            }
        } else {
            compact
        };

        let card_markdown = if is_unconfigured_provider {
            if is_zh {
                format!("⚠️ **未配置可用的 AI 供应商**\n\n{detail}")
            } else {
                format!("⚠️ **AI Provider Not Ready**\n\n{detail}")
            }
        } else if is_provider_request_err {
            if is_zh {
                format!("⚠️ **AI 服务请求失败**\n\n{detail}")
            } else {
                format!("⚠️ **AI Provider Request Failed**\n\n{detail}")
            }
        } else if is_zh {
            format!("⚠️ **本地 AI 执行失败**\n\n{detail}")
        } else {
            format!("⚠️ **Local AI Turn Failed**\n\n{detail}")
        };

        let keyboard = if is_unconfigured_provider {
            Some(vec![vec![InlineKeyboardButton {
                text: if is_zh {
                    "⚙️ 打开 AI 供应商设置".to_string()
                } else {
                    "⚙️ Open AI Provider Settings".to_string()
                },
                button_type: InlineButtonType::Callback("hermes:open_ai_providers".to_string()),
            }]])
        } else {
            None
        };

        let toast_summary = if is_unconfigured_provider {
            if is_zh {
                "AI 供应商未就绪，请点击消息按钮配置".to_string()
            } else {
                "AI provider unavailable — tap card button to configure".to_string()
            }
        } else if is_provider_request_err {
            if is_zh {
                "AI 服务请求失败，详情见会话卡片".to_string()
            } else {
                "AI provider request failed — see chat message".to_string()
            }
        } else if is_zh {
            "本地 AI 执行失败，详情见会话卡片".to_string()
        } else {
            "Local AI turn failed — see chat message".to_string()
        };

        (card_markdown, keyboard, toast_summary)
    }

    /// Fallback remote anchor from SQLite cached chat history when `chat_id` has not yet been
    /// loaded into memory (e.g., background turn error or browser card before opening the chat).
    pub(crate) fn fallback_cached_remote_anchor(&self, chat_id: u64) -> u64 {
        self.client
            .local_store
            .get_cached_chat_history(chat_id)
            .and_then(|snap| snap.messages.last().map(|m| m.message_id))
            .unwrap_or(0)
    }

    /// Serializes and persists a single strictly-local timeline item (`MessageItemModel`) to SQLite
    /// `local_chat_messages` so error cards, browser takeover/QR/captcha/vault/connector cards,
    /// plan cards, compaction markers, and local dividers survive reloads, chat switches, and restarts.
    pub(crate) fn persist_local_chat_message_record(
        &self,
        chat_id: u64,
        model: &MessageItemModel,
        anchor_remote_msg_id: u64,
        created_at_ms: i64,
    ) {
        if chat_id == 0 || model.id == 0 || !model.is_local_only() {
            return;
        }
        let Ok(payload_json) = serde_json::to_string(model) else {
            return;
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.client.local_store.upsert_local_chat_message(
            fabushi_client::cache::PersistedLocalChatMessage {
                chat_id,
                local_msg_id: model.id,
                anchor_remote_msg_id,
                created_at_ms: if created_at_ms > 0 {
                    created_at_ms
                } else {
                    now_ms
                },
                updated_at_ms: now_ms,
                payload_json,
            },
        );
    }

    /// Looks up `local_msg_id` in `ConversationStage`, records its chronological anchor if absent,
    /// advances the local ID watermark, and persists it to SQLite.
    pub(crate) fn persist_local_chat_message_from_stage(
        &mut self,
        chat_id: u64,
        local_msg_id: u64,
        cx: &mut Context<Self>,
    ) {
        if chat_id == 0 || local_msg_id == 0 {
            return;
        }
        let fallback_anchor = self.fallback_cached_remote_anchor(chat_id);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let found = self.stage.update(cx, |st, _| {
            let model = st.find_message_in_chat(chat_id, local_msg_id)?;
            if !model.is_local_only() {
                return None;
            }
            let (anchor, created_ms) = st.record_local_message_anchor_if_absent(
                chat_id,
                model.id,
                fallback_anchor,
                now_ms,
            );
            Some((model, anchor, created_ms))
        });
        if let Some((model, anchor, created_ms)) = found {
            self.bot_browser.ensure_next_local_msg_id_above(model.id);
            self.persist_local_chat_message_record(chat_id, &model, anchor, created_ms);
        }
    }

    /// Finds a `LocalBotAssistCard` by `card_id` in `ConversationStage` (Main Chat or Side Chat)
    /// and persists its latest payload/status/image snapshot to SQLite.
    pub(crate) fn persist_bot_assist_card_by_id(
        &mut self,
        chat_id_opt: Option<u64>,
        card_id: &str,
        cx: &mut Context<Self>,
    ) {
        let found_tuple = self
            .stage
            .read(cx)
            .find_bot_assist_card_message_with_thread(chat_id_opt, card_id);
        let Some((chat_id, thread_id_opt, model)) = found_tuple else {
            return;
        };
        self.bot_browser.ensure_next_local_msg_id_above(model.id);
        self.bot_browser
            .card_locations
            .entry(card_id.to_string())
            .or_insert((chat_id, model.id));
        self.bot_browser
            .card_threads
            .insert(card_id.to_string(), thread_id_opt.clone());
        if let Some(tid) = thread_id_opt {
            self.persist_side_chat_messages_for_thread(chat_id, &tid, cx);
            return;
        }
        let fallback_anchor = self.fallback_cached_remote_anchor(chat_id);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let (anchor, created_ms) = self.stage.update(cx, |st, _| {
            st.record_local_message_anchor_if_absent(chat_id, model.id, fallback_anchor, now_ms)
        });
        self.persist_local_chat_message_record(chat_id, &model, anchor, created_ms);
    }

    /// Persists every `ConnectorAction` card matching `app_id` after bulk resolution.
    pub(crate) fn persist_connector_cards_for_app(&mut self, app_id: &str, cx: &mut Context<Self>) {
        let cards = self
            .stage
            .read(cx)
            .find_connector_card_messages_for_app(app_id);
        let now_ms = chrono::Utc::now().timestamp_millis();
        for (chat_id, model) in cards {
            let fallback_anchor = self.fallback_cached_remote_anchor(chat_id);
            let (anchor, created_ms) = self.stage.update(cx, |st, _| {
                st.record_local_message_anchor_if_absent(chat_id, model.id, fallback_anchor, now_ms)
            });
            self.bot_browser.ensure_next_local_msg_id_above(model.id);
            self.persist_local_chat_message_record(chat_id, &model, anchor, created_ms);
        }
    }

    /// Hydrates persisted Side Chat (`旁聊`) tabs, active selection, and per-thread messages from
    /// SQLite `LocalStore` into `ConversationStage` when `chat_id` does not yet have in-memory
    /// side-chat state.
    ///
    /// Returns all hydrated `MessageItemModel`s so callers can advance `bot_browser.next_local_msg_id`
    /// above every persisted side-chat local ID across restarts.
    ///
    /// CRITICAL INVARIANT: When `st.active_chat_id == Some(chat_id)` and `active_thread_id`
    /// transitions from `None` (Main Chat) to `Some(active_tid)`, we MUST preserve `st.messages`
    /// into `st.chat_histories[chat_id]` and immediately swap `st.messages` to the hydrated side
    /// chat's messages BEFORE any subsequent `st.set_chat(chat_id, ...)` call — otherwise
    /// `set_chat` would save Main Chat's `st.messages` back into `st.thread_messages[(chat_id, active_tid)]`,
    /// overwriting and losing the Side Chat's messages after restart!
    pub(crate) fn hydrate_persisted_side_chats_for_chat(
        &self,
        chat_id: u64,
        st: &mut crate::views::conversation_stage::ConversationStage,
    ) -> Vec<MessageItemModel> {
        hydrate_persisted_side_chats_from_store(&self.client.local_store, chat_id, st)
    }

    /// Persists the ordered Side Chat (`旁聊`) tab list and active thread selection for `chat_id`
    /// to SQLite `LocalStore`.
    pub(crate) fn persist_side_chat_threads_for_chat(&self, chat_id: u64, cx: &App) {
        if chat_id == 0 {
            return;
        }
        let (tabs, active_tid) = {
            let st = self.stage.read(cx);
            if st.active_chat_id == Some(chat_id) {
                let active = if st.draft_side_chat {
                    None
                } else {
                    st.active_thread_id.clone()
                };
                (st.thread_tabs.clone(), active)
            } else {
                (
                    st.chat_thread_tabs
                        .get(&chat_id)
                        .cloned()
                        .unwrap_or_default(),
                    st.chat_active_thread_ids.get(&chat_id).cloned(),
                )
            }
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        let records: Vec<fabushi_client::cache::PersistedSideChatThread> = tabs
            .into_iter()
            .enumerate()
            .map(|(idx, (thread_id, title))| {
                let is_active = active_tid.as_deref() == Some(thread_id.as_str());
                fabushi_client::cache::PersistedSideChatThread {
                    chat_id,
                    thread_id,
                    title,
                    sort_order: idx as i64,
                    is_active,
                    created_at_ms: now_ms,
                    updated_at_ms: now_ms,
                }
            })
            .collect();
        self.client
            .local_store
            .replace_side_chat_threads(chat_id, records);
    }

    /// Persists all messages belonging to Side Chat `(chat_id, thread_id)` to SQLite `LocalStore`.
    pub(crate) fn persist_side_chat_messages_for_thread(
        &self,
        chat_id: u64,
        thread_id: &str,
        cx: &App,
    ) {
        let tid = thread_id.trim();
        if chat_id == 0 || tid.is_empty() {
            return;
        }
        let messages: Vec<MessageItemModel> = {
            let st = self.stage.read(cx);
            if st.is_viewing_thread(chat_id, Some(tid)) {
                st.messages.clone()
            } else {
                st.thread_messages
                    .get(&(chat_id, tid.to_string()))
                    .cloned()
                    .unwrap_or_default()
            }
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut records = Vec::with_capacity(messages.len());
        for (idx, model) in messages.iter().enumerate() {
            if let Ok(payload_json) = serde_json::to_string(model) {
                records.push(fabushi_client::cache::PersistedSideChatMessage {
                    chat_id,
                    thread_id: tid.to_string(),
                    msg_id: model.id,
                    sort_seq: idx as i64,
                    created_at_ms: now_ms,
                    updated_at_ms: now_ms,
                    payload_json,
                });
            }
        }
        self.client
            .local_store
            .replace_side_chat_messages(chat_id, tid, records);
    }

    /// Synchronizes SQLite persistence, composer placeholder/busy state, stage activity indicator,
    /// and context-window meter whenever the user switches between Main Chat and a Side Chat.
    pub(crate) fn on_stage_thread_changed(
        &mut self,
        chat_id: u64,
        thread_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let normalized_tid = thread_id
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        self.persist_side_chat_threads_for_chat(chat_id, cx);
        self.client
            .local_store
            .set_active_side_chat_thread(chat_id, normalized_tid.as_deref());

        let (active_label, is_draft) = {
            let st = self.stage.read(cx);
            if st.active_chat_id == Some(chat_id) {
                (
                    st.active_thread_label().map(str::to_string),
                    st.draft_side_chat,
                )
            } else {
                (None, false)
            }
        };
        let thread_busy =
            !is_draft && self.has_running_local_turn_in_thread(chat_id, normalized_tid.as_deref());
        let thinking_txt =
            tr_str(self.active_lang_id(), "正在思考…", "Thinking…").to_string();

        self.stage.update(cx, |st, st_cx| {
            if st.active_chat_id == Some(chat_id) {
                st.set_live_agent_steps(Vec::new());
                if thread_busy {
                    if st.bot_activity_state.eq_ignore_ascii_case("idle") {
                        st.set_bot_activity("thinking", Some(thinking_txt.clone()));
                        st.start_bot_activity_ticker(st_cx);
                    }
                } else {
                    st.set_bot_activity("idle", None);
                }
                st_cx.notify();
            }
        });
        self.composer.update(cx, |c, ccx| {
            c.set_side_chat_placeholder(active_label);
            c.set_agent_busy(thread_busy);
            ccx.notify();
        });
        self.refresh_chat_context_usage(chat_id, cx);
    }

    /// Synchronously flushes any in-progress streaming reveal, persists all hydrated in-memory
    /// Side Chat threads and message timelines to SQLite, flushes the workspace tab session,
    /// and executes `PRAGMA wal_checkpoint(TRUNCATE)` on `LocalStore` so self-update relaunch or
    /// app exit never loses recently sent or received messages.
    pub(crate) fn flush_persisted_chat_state_before_exit(&mut self, cx: &mut Context<Self>) {
        let (chat_ids_with_threads, thread_keys_to_persist): (
            std::collections::BTreeSet<u64>,
            Vec<(u64, String)>,
        ) = self.stage.update(cx, |st, _| {
            st.flush_streaming_reveal();
            let mut cids = std::collections::BTreeSet::new();
            let mut keys: Vec<(u64, String)> = Vec::new();
            let mut seen_keys: std::collections::HashSet<(u64, String)> =
                std::collections::HashSet::new();

            if let Some(active_cid) = st.active_chat_id {
                if !st.thread_tabs.is_empty() {
                    cids.insert(active_cid);
                }
                if !st.draft_side_chat {
                    if let Some(ref active_tid) = st.active_thread_id {
                        st.thread_messages
                            .insert((active_cid, active_tid.clone()), st.messages.clone());
                        cids.insert(active_cid);
                        if seen_keys.insert((active_cid, active_tid.clone())) {
                            keys.push((active_cid, active_tid.clone()));
                        }
                    }
                }
            }
            for (&cid, tabs) in &st.chat_thread_tabs {
                if !tabs.is_empty() {
                    cids.insert(cid);
                }
            }
            for ((cid, tid), msgs) in &st.thread_messages {
                if *cid > 0 && !tid.trim().is_empty() && !msgs.is_empty() {
                    cids.insert(*cid);
                    if seen_keys.insert((*cid, tid.clone())) {
                        keys.push((*cid, tid.clone()));
                    }
                }
            }
            (cids, keys)
        });

        for cid in chat_ids_with_threads {
            self.persist_side_chat_threads_for_chat(cid, cx);
        }
        for (cid, tid) in thread_keys_to_persist {
            self.persist_side_chat_messages_for_thread(cid, &tid, cx);
        }
        self.flush_workspace_tab_session_now(cx);
        self.client.local_store.flush_and_checkpoint();
        let _ = self.keep_awake.set_enabled(false);
    }

    /// Converts a persisted unarchived Main Chat local bot reply into a `MessageItemModel` so
    /// startup hydration displays it immediately on Frame 0 before server archiving finishes.
    pub(crate) fn build_pending_bot_archive_model(
        entry: &fabushi_client::cache::PersistedPendingBotArchive,
        fallback_peer_name: &str,
        fallback_initials: &str,
        fallback_color: u32,
    ) -> MessageItemModel {
        let sender_name = if !entry.sender_name.trim().is_empty() {
            entry.sender_name.trim().to_string()
        } else if !fallback_peer_name.trim().is_empty() {
            fallback_peer_name.trim().to_string()
        } else {
            "Fabushi AI".to_string()
        };
        let avatar_initials = {
            let i = derive_initials(&sender_name);
            if !i.is_empty() {
                i
            } else if !fallback_initials.trim().is_empty() {
                fallback_initials.to_string()
            } else {
                "FA".to_string()
            }
        };
        let avatar_color = if entry.bot_user_id > 0 {
            peer_avatar_color(entry.bot_user_id as u64)
        } else {
            fallback_color
        };
        MessageItemModel {
            id: entry.client_nonce,
            sender_id: entry.bot_user_id.max(0) as u64,
            sender_name,
            avatar_initials,
            avatar_color,
            direction: MessageDirection::Incoming,
            timestamp: format_authoritative_timestamp(Some(entry.created_at_ms)),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: entry.text.clone(),
                is_edited: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        }
    }

    /// Replays any Main Chat local Fabushi Bot replies persisted in `pending_local_bot_archives`
    /// (e.g. interrupted by update/restart or transient offline errors) idempotently by
    /// `client_nonce` and reconciles their local nonce to the authoritative `server_id`.
    pub(crate) fn flush_pending_local_bot_archives(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let all_pending = self.client.local_store.list_all_pending_local_bot_archives();
        if all_pending.is_empty() {
            return;
        }
        let runtime = self.client.runtime().clone();
        let chat_commit_chain = Arc::clone(&self.session_sync.chat_commit_chain);
        for (chat_id, entries) in all_pending {
            for entry in entries {
                if entry.chat_id == 0
                    || entry.client_nonce == 0
                    || entry.bot_user_id <= 0
                    || entry.text.trim().is_empty()
                {
                    self.client
                        .local_store
                        .delete_pending_local_bot_archive(entry.chat_id, entry.client_nonce);
                    continue;
                }
                let fence_arc = fence.clone();
                let rt = runtime.clone();
                let mut commit_ticket = chat_commit_chain.enqueue(chat_id);
                cx.spawn(async move |weak_arc: WeakEntity<Self>, app_bg: &mut AsyncApp| {
                    if !fence_arc.preflight_ui(&weak_arc, app_bg).await {
                        drop(commit_ticket);
                        return;
                    }
                    let req = ArchiveLocalBotReplyRequest {
                        bot_user_id: entry.bot_user_id,
                        text: entry.text.clone(),
                        reply_to_msg_id: None,
                        client_nonce: Some(entry.client_nonce),
                        ..Default::default()
                    };
                    let res = rt
                        .spawn({
                            let fence_net = fence_arc.clone();
                            async move {
                                commit_ticket.wait_turn().await;
                                let out = fence_net
                                    .client
                                    .archive_local_bot_reply_with_token(
                                        &fence_net.token,
                                        fence_net.client_epoch,
                                        chat_id as i64,
                                        &req,
                                    )
                                    .await;
                                drop(commit_ticket);
                                out
                            }
                        })
                        .await;
                    let Ok(archive_res) = res else {
                        return;
                    };
                    let _ = weak_arc.update(app_bg, |shell, cx| {
                        if !fence_arc.is_valid(shell) {
                            return;
                        }
                        match archive_res {
                            Ok(archived) => {
                                let server_id = u64::try_from(archived.message_id).unwrap_or(0);
                                let pts = archived.pts;
                                if pts > 0 {
                                    shell
                                        .client
                                        .sync_coordinator
                                        .set_pts(ChatId(chat_id as i64), pts);
                                }
                                if server_id > 0 {
                                    let is_latest = shell.stage.update(cx, |st, st_cx| {
                                        let mut changed = false;
                                        let mut remapped = false;
                                        if st.is_viewing_main_chat(chat_id)
                                            && reconcile_stage_message_list(
                                                &mut st.messages,
                                                entry.client_nonce,
                                                server_id,
                                                DeliveryStatus::Read,
                                            )
                                        {
                                            st.remap_message_id(entry.client_nonce, server_id);
                                            st.row_height_cache.rebuild_prefix_sums(&st.messages);
                                            changed = true;
                                            remapped = true;
                                        }
                                        if let Some(hist) = st.chat_histories.get_mut(&chat_id) {
                                            if reconcile_stage_message_list(
                                                hist,
                                                entry.client_nonce,
                                                server_id,
                                                DeliveryStatus::Read,
                                            ) && !remapped
                                            {
                                                st.remap_message_id(entry.client_nonce, server_id);
                                            }
                                        }
                                        st.pending_local_bot_nonces.remove(&entry.client_nonce);
                                        let latest = st.is_latest_message_in_chat(chat_id, server_id);
                                        if changed {
                                            st_cx.notify();
                                        }
                                        latest
                                    });
                                    let msg_date = if archived.date_ms > 0 {
                                        archived.date_ms
                                    } else {
                                        entry.created_at_ms
                                    };
                                    shell.client.local_store.remap_local_message_anchor(
                                        chat_id,
                                        entry.client_nonce,
                                        server_id,
                                    );
                                    shell.client.local_store.upsert_cached_historical_message(
                                        chat_id,
                                        fabushi_client::HistoricalMessage {
                                            message_id: server_id,
                                            sender_id: entry.bot_user_id.max(0) as u64,
                                            text: entry.text.clone(),
                                            content: None,
                                            date: Some(msg_date),
                                            reply_to: None,
                                            is_outgoing: Some(false),
                                            reply_to_info: None,
                                            reactions: Vec::new(),
                                            ttl_seconds: None,
                                            expires_at_ms: None,
                                            send_as_peer_id: None,
                                            reactions_authoritative: false,
                                            ..Default::default()
                                        },
                                    );
                                    if is_latest {
                                        shell.client.local_store.update_cached_dialog_preview(
                                            chat_id,
                                            super::shell_pts_updates::format_sidebar_preview(
                                                &entry.text,
                                            ),
                                            msg_date,
                                            None,
                                        );
                                    }
                                } else {
                                    shell.stage.update(cx, |st, _| {
                                        st.pending_local_bot_nonces.remove(&entry.client_nonce);
                                    });
                                }
                                shell.client.local_store.delete_pending_local_bot_archive(
                                    chat_id,
                                    entry.client_nonce,
                                );
                                cx.notify();
                            }
                            Err(fabushi_client::HttpClientError::Api {
                                status: 400 | 403 | 404 | 422,
                                ..
                            }) => {
                                shell.stage.update(cx, |st, _| {
                                    st.pending_local_bot_nonces.remove(&entry.client_nonce);
                                });
                                shell.client.local_store.delete_pending_local_bot_archive(
                                    chat_id,
                                    entry.client_nonce,
                                );
                            }
                            Err(_) => {}
                        }
                    });
                })
                .detach();
            }
        }
    }

    /// Resolves the active Side Chat thread ID for `chat_id`, materializing an active blank
    /// `draft_side_chat` using `title_seed` so non-plain-text sends (silent text, attachments,
    /// edited media) land in and persist to the materialized Side Chat.
    pub(crate) fn resolve_or_materialize_target_side_chat(
        &mut self,
        chat_id: u64,
        title_seed: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let (target_tid, active_label, materialized) = self.stage.update(cx, |st, st_cx| {
            if st.active_chat_id != Some(chat_id) {
                return (None, None, false);
            }
            if st.draft_side_chat {
                let tid = st.materialize_draft_side_chat(title_seed);
                let label = st.active_thread_label().map(str::to_string);
                st_cx.notify();
                (Some(tid), label, true)
            } else {
                (
                    st.active_thread_id.clone(),
                    st.active_thread_label().map(str::to_string),
                    false,
                )
            }
        });
        if materialized {
            self.composer.update(cx, |c, ccx| {
                c.set_side_chat_placeholder(active_label);
                ccx.notify();
            });
            self.persist_side_chat_threads_for_chat(chat_id, cx);
        }
        target_tid
    }

    /// Appends `message` to Side Chat `(chat_id, thread_id)` (updating both the live stage when
    /// currently viewing that thread and `thread_messages`) and persists threads + timeline to SQLite.
    pub(crate) fn append_and_persist_side_chat_message(
        &mut self,
        chat_id: u64,
        thread_id: &str,
        message: MessageItemModel,
        meta_override: Option<crate::views::stage::rich_meta::MessageRichMeta>,
        cx: &mut Context<Self>,
    ) {
        let msg_id = message.id;
        self.stage.update(cx, |st, st_cx| {
            let meta = st.message_meta.entry(msg_id).or_default();
            if let Some(m) = meta_override {
                *meta = m;
            } else if meta.timestamp_unix == 0 {
                meta.timestamp_unix = chrono::Utc::now().timestamp();
            }
            if st.is_viewing_thread(chat_id, Some(thread_id)) {
                st.add_message(message);
                st_cx.notify();
            } else {
                let hist = st
                    .thread_messages
                    .entry((chat_id, thread_id.to_string()))
                    .or_default();
                if !hist.iter().any(|m| m.id == msg_id) {
                    hist.push(message);
                }
            }
        });
        self.persist_side_chat_threads_for_chat(chat_id, cx);
        self.persist_side_chat_messages_for_thread(chat_id, thread_id, cx);
    }

    /// Clears persisted strictly-local messages, Side Chats, active local turns & in-memory card
    /// tracking for `chat_id` (called only on explicit history clear, chat delete, or secret-chat destruction).
    pub(crate) fn clear_persisted_local_messages_for_chat(&mut self, chat_id: u64) {
        self.stop_all_local_turns_for_chat(chat_id);
        self.client.local_store.clear_local_chat_messages(chat_id);
        self.client.local_store.clear_side_chats_for_chat(chat_id);
        self.client
            .local_store
            .clear_pending_local_bot_archives(chat_id);
        self.bot_browser.clear_card_locations_for_chat(chat_id);
    }

    /// Inserts a structured local Bot error card into `ConversationStage`'s Main Chat, persists
    /// it to SQLite, clears typing/activity indicators, updates the sidebar preview, and shows a toast.
    pub fn apply_local_fabushi_turn_error_to_shell(
        &mut self,
        chat_id: u64,
        bot_user_id: i64,
        bot_display_name: &str,
        err: &str,
        cx: &mut Context<Self>,
    ) {
        self.apply_local_fabushi_turn_error_to_shell_in_thread(
            chat_id,
            None,
            bot_user_id,
            bot_display_name,
            err,
            cx,
        );
    }

    /// Thread-scoped variant of [`Self::apply_local_fabushi_turn_error_to_shell`] so Side Chat
    /// errors stay strictly inside their Side Chat and never leak into Main Chat or sidebar preview.
    pub fn apply_local_fabushi_turn_error_to_shell_in_thread(
        &mut self,
        chat_id: u64,
        thread_id: Option<&str>,
        bot_user_id: i64,
        bot_display_name: &str,
        err: &str,
        cx: &mut Context<Self>,
    ) {
        let normalized_tid = thread_id.map(str::trim).filter(|t| !t.is_empty());
        let is_side_chat = normalized_tid.is_some();
        let is_zh = self.active_lang_id().starts_with("zh");
        let needs_provider_cta = self.bot_browser.local_fabushi.as_ref().is_some_and(|host| {
            let uid = self.session_sync.user_id.map(|id| id.to_string());
            host.engine_for_bot((bot_user_id > 0).then_some(bot_user_id))
                .resolve_providers(uid.as_deref())
                .needs_provider_selection()
        });
        let (card_text, bot_keyboard, toast_summary) =
            Self::build_local_fabushi_error_card(err, is_zh, needs_provider_cta);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let ts = format_authoritative_timestamp(Some(now_ms));
        let sender_name = if bot_display_name.trim().is_empty() {
            "Fabushi AI".to_string()
        } else {
            bot_display_name.trim().to_string()
        };
        let initials = {
            let i = derive_initials(&sender_name);
            if i.is_empty() { "FA".to_string() } else { i }
        };
        let color = peer_avatar_color(bot_user_id.max(1) as u64);
        let local_id = self.bot_browser.next_ephemeral_local_msg_id();

        if !is_side_chat {
            self.sidebar.update(cx, |sb, sb_cx| {
                sb.set_typing(chat_id, None);
                sb.set_bot_execution_state(chat_id, "failed");
                if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == chat_id) {
                    d.last_message = super::shell_pts_updates::format_sidebar_preview(&card_text);
                    d.timestamp = ts.clone();
                    d.delivery_status = DialogDeliveryStatus::Read;
                }
                sb_cx.notify();
            });
        }
        let model = MessageItemModel {
            id: local_id,
            sender_id: bot_user_id.max(0) as u64,
            sender_name,
            avatar_initials: initials,
            avatar_color: color,
            direction: MessageDirection::Incoming,
            timestamp: ts,
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: card_text,
                is_edited: false,
            },
            bot_keyboard,
            is_pinned: false,
        };
        let fallback_anchor = self.fallback_cached_remote_anchor(chat_id);
        let (anchor, created_ms) = self.stage.update(cx, |st, st_cx| {
            if st.is_viewing_thread(chat_id, normalized_tid) {
                st.set_bot_activity("idle", None);
            }
            let anchor_pair = if !is_side_chat {
                st.record_local_message_anchor_if_absent(chat_id, local_id, fallback_anchor, now_ms)
            } else {
                (0, now_ms)
            };
            st.message_meta.entry(local_id).or_default().timestamp_unix = now_ms / 1000;
            st.insert_local_message_in_thread(chat_id, normalized_tid, model.clone());
            st_cx.notify();
            anchor_pair
        });
        if let Some(tid) = normalized_tid {
            self.persist_side_chat_messages_for_thread(chat_id, tid, cx);
        } else {
            self.persist_local_chat_message_record(chat_id, &model, anchor, created_ms);
        }
        if self.is_chat_visible_for_toast(chat_id, cx) {
            self.show_chat_toast(chat_id, toast_summary, 3200, cx);
        }
        let _ = self.intercept_fabushi_quota_error(err, cx);
        let lower_err = err.to_ascii_lowercase();
        if lower_err.contains("provider_error")
            || lower_err.contains("all providers exhausted")
            || lower_err.contains("oauth")
            || lower_err.contains("invalid_grant")
            || lower_err.contains("authentication")
            || lower_err.contains("token refresh failed")
            || lower_err.contains("http 401")
            || lower_err.contains("http 403")
        {
            if let Some(ref host) = self.bot_browser.local_fabushi {
                if let Some(uid) = self.session_sync.user_id {
                    host.core_engine()
                        .persist_user_providers_state(&uid.to_string());
                }
                host.sync_all_providers();
            }
            self.refresh_magpie_state(cx);
        }
    }

    fn append_local_vault_notice(
        &mut self,
        chat_id_opt: Option<u64>,
        notice_prefix: &str,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(chat_id) = chat_id_opt else {
            return;
        };
        let local_id = self.bot_browser.next_ephemeral_local_msg_id();
        let _ = notice_prefix;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let ts = format_authoritative_timestamp(Some(now_ms));
        let model = MessageItemModel {
            id: local_id,
            sender_id: 0,
            sender_name: tr_str(
                self.active_lang_id(),
                "本地安全保险库",
                "Local Security Vault",
            )
            .to_string(),
            avatar_initials: "🔐".to_string(),
            avatar_color: 0x0F766E,
            direction: MessageDirection::Incoming,
            timestamp: ts,
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Service {
                text,
                service_type: ServiceType::SecurityKeyChanged,
            },
            bot_keyboard: None,
            is_pinned: false,
        };
        let chat_exists = self.stage.read(cx).active_chat_id == Some(chat_id)
            || self
                .sidebar
                .read(cx)
                .dialogs
                .iter()
                .any(|d| d.id == chat_id);
        if !chat_exists {
            return;
        }
        let fallback_anchor = self.fallback_cached_remote_anchor(chat_id);
        let (anchor, created_ms) = self.stage.update(cx, |st, st_cx| {
            let anchor_pair = st.record_local_message_anchor_if_absent(
                chat_id,
                local_id,
                fallback_anchor,
                now_ms,
            );
            st.insert_local_main_chat_message(chat_id, model.clone());
            st_cx.notify();
            anchor_pair
        });
        self.persist_local_chat_message_record(chat_id, &model, anchor, created_ms);
    }

    pub(super) fn resolve_bot_card_chat_id(
        &self,
        card_id: &str,
        event_chat_id: Option<i64>,
        cx: &App,
    ) -> Option<u64> {
        event_chat_id
            .and_then(|cid| u64::try_from(cid).ok())
            .filter(|&cid| cid > 0)
            .or_else(|| {
                self.bot_browser
                    .card_locations
                    .get(card_id)
                    .map(|&(c, _)| c)
            })
            .or_else(|| {
                resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                )
            })
    }

    fn spawn_bot_browser_event_listener(
        &self,
        orchestrator: Arc<BotBrowserOrchestrator>,
        expected_gen: u64,
        cx: &mut Context<Self>,
    ) {
        let mut rx = orchestrator.subscribe_events();
        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                loop {
                    match rx.recv().await {
                        Ok(ev) => {
                            let keep_running = weak_shell
                                .update(app, |shell, cx| {
                                    if shell.bot_browser.listener_generation != expected_gen {
                                        return false;
                                    }
                                    shell.apply_bot_browser_event(ev, cx);
                                    true
                                })
                                .unwrap_or(false);
                            if !keep_running {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            },
        )
        .detach();
    }

    fn spawn_bot_browser_registry_listener(&self, expected_gen: u64, cx: &mut Context<Self>) {
        let mut rx = self.bot_browser.browser_registry.subscribe();
        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                loop {
                    match rx.recv().await {
                        Ok(ev) => {
                            let keep_running = weak_shell
                                .update(app, |shell, cx| {
                                    if shell.bot_browser.listener_generation != expected_gen {
                                        return false;
                                    }
                                    shell.apply_browser_automation_event(ev, cx);
                                    true
                                })
                                .unwrap_or(false);
                            if !keep_running {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            },
        )
        .detach();
    }

    fn extract_chat_id_from_browser_session_id(session_id: &str) -> Option<u64> {
        let rest = session_id
            .strip_prefix("local_chat_")
            .or_else(|| session_id.strip_prefix("local_group_"))?;
        let digits = rest.split('_').next()?;
        digits.parse::<u64>().ok().filter(|&cid| cid > 0)
    }

    /// Resolves the Side Chat `thread_id` (or `None` for Main Chat) that owns `session_id` in
    /// `chat_id`, ensuring browser takeover cards and domain approvals always land in the exact
    /// conversation thread the user is interacting with.
    fn resolve_browser_session_thread_id(
        &self,
        chat_id: u64,
        session_id: &str,
        explicit_thread_id: Option<&str>,
        cx: &App,
    ) -> Option<String> {
        if let Some(tid) = explicit_thread_id.map(str::trim).filter(|t| !t.is_empty()) {
            return Some(tid.to_string());
        }
        if let Some((owner_cid, tid_opt)) = self.bot_browser.browser_session_threads.get(session_id)
        {
            if *owner_cid == chat_id {
                return tid_opt.clone();
            }
        }
        if let Some(tid) = extract_thread_id_from_local_session_id(session_id) {
            return Some(tid);
        }
        if let Some(tid) = self
            .bot_browser
            .browser_registry
            .tab_owner_thread_id(session_id)
        {
            return Some(tid);
        }
        let stage_active_tid = {
            let st = self.stage.read(cx);
            if st.active_chat_id == Some(chat_id) && !st.draft_side_chat {
                st.active_thread_id.clone()
            } else {
                None
            }
        };
        let (main_running, running_side_threads): (bool, Vec<String>) = {
            let guard = self.bot_browser.active_local_turns.lock();
            let mut main = false;
            let mut sides = Vec::new();
            for (cid, tid_opt) in guard.keys() {
                if *cid == chat_id {
                    match tid_opt {
                        Some(tid) => sides.push(tid.clone()),
                        None => main = true,
                    }
                }
            }
            (main, sides)
        };
        if !running_side_threads.is_empty() && !main_running {
            if let Some(ref active_tid) = stage_active_tid {
                if running_side_threads.iter().any(|t| t == active_tid) {
                    return Some(active_tid.clone());
                }
            }
            if running_side_threads.len() == 1 {
                return running_side_threads.into_iter().next();
            }
        }
        if !main_running {
            return stage_active_tid;
        }
        None
    }

    fn extract_bot_id_from_browser_session_id(session_id: &str) -> Option<i64> {
        let rest = session_id
            .strip_prefix("local_chat_")
            .or_else(|| session_id.strip_prefix("local_group_"))?;
        let (_, bot_part) = rest.split_once("_bot_")?;
        let digits = bot_part.split('_').next()?;
        digits.parse::<i64>().ok().filter(|&bid| bid > 0)
    }

    fn derive_browser_origin(url: &str) -> String {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        bot_browser::NormalizedOrigin::parse(trimmed)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| trimmed.to_string())
    }

    /// Decides whether an incoming background bot browser event for `incoming_session_id`
    /// should switch the foreground browser tab in UI, or synchronize silently in the background.
    ///
    /// In fullscreen mode (`side_panel_maximized`) or full built-in browser view, bot automation
    /// MUST operate directly on its own tab without switching the user's currently displayed tab.
    pub fn should_activate_bot_browser_tab_in_ui(
        side_panel_open: bool,
        side_panel_maximized: bool,
        active_panel_is_browser: bool,
        active_tab_id: Option<&str>,
        incoming_session_id: &str,
        only_untouched_default_tab: bool,
    ) -> bool {
        if active_tab_id == Some(incoming_session_id) {
            return true;
        }
        if side_panel_maximized || active_panel_is_browser {
            return active_tab_id.is_none();
        }
        if side_panel_open {
            return active_tab_id.is_none() || only_untouched_default_tab;
        }
        true
    }

    fn should_activate_bot_session_in_browser_ui(
        &self,
        bw: &Entity<BrowserWorkspace>,
        session_id: &str,
        cx: &App,
    ) -> bool {
        let r = bw.read(cx);
        let sid = session_id.trim();
        let untouched_default = r.has_only_untouched_default_tab();
        if !untouched_default && !r.task_spaces.should_allow_background_agent_focus(sid) {
            return false;
        }
        Self::should_activate_bot_browser_tab_in_ui(
            self.bot_fusion.side_panel.state.open,
            self.bot_fusion.side_panel.state.maximized,
            self.active_panel == ActiveWorkspacePanel::Browser,
            r.session.active_tab_id.as_deref(),
            sid,
            untouched_default,
        )
    }

    /// Synchronizes live `BrowserAutomationEvent`s emitted by any bot browser session into:
    /// 1. The built-in `BrowserWorkspace` (tabs + live `CdpViewportSurface` backend/frame) without
    ///    switching away from the user's currently displayed tab in fullscreen or active browsing
    /// 2. OpenBot-aligned `BrowserTakeoverCard` in chat ONLY when human takeover is requested
    ///    (`TakeoverRequested` / `needs_takeover == true`), never on routine page navigation
    /// 3. The Right Side Panel Browser (auto-opened only when closed and `auto_open_agent_pages`
    ///    is enabled, never hijacking fullscreen pages or custom tabs) and Bot Profile
    pub fn apply_browser_automation_event(
        &mut self,
        event: fabushi_agent::hermes::browser_session::BrowserAutomationEvent,
        cx: &mut Context<Self>,
    ) {
        use fabushi_agent::hermes::browser_session::BrowserAutomationEvent;

        match event {
            BrowserAutomationEvent::FrameUpdated {
                session_id,
                url,
                title,
                png_bytes,
                status_label,
                needs_takeover,
                takeover_reason,
            } => {
                let active_chat_id = resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                );
                let owner_chat_id = self
                    .bot_browser
                    .browser_registry
                    .tab_owner_chat_id(&session_id)
                    .and_then(|c| (c > 0).then_some(c as u64))
                    .or_else(|| Self::extract_chat_id_from_browser_session_id(&session_id))
                    .or_else(|| self.bot_fusion.browser_tab_owner_chat(&session_id))
                    .or(active_chat_id);
                let is_active_chat_owner =
                    owner_chat_id.is_none() || owner_chat_id == active_chat_id;
                let is_floated = self
                    .floating_tabs
                    .detached_browser_tab_ids()
                    .contains(&session_id);
                if !is_floated {
                    if let Some(ocid) = owner_chat_id {
                        self.register_browser_tab_for_chat(
                            Some(ocid),
                            session_id.clone(),
                            true,
                            true,
                            cx,
                        );
                    } else {
                        let bound = self.ensure_active_side_panel_chat_bound(cx);
                        self.register_browser_tab_for_chat(
                            bound,
                            session_id.clone(),
                            true,
                            true,
                            cx,
                        );
                    }
                }
                if let Some(live_sess) = self.bot_browser.browser_registry.get_session(&session_id)
                {
                    let backend = live_sess.backend();
                    let uses_native_cef = backend.cef_surface_target().is_some();
                    let raw_mode = live_sess.control_mode();
                    let mode = if needs_takeover
                        && !matches!(
                            raw_mode,
                            bot_browser::BrowserControlMode::UserTakeover { .. }
                                | bot_browser::BrowserControlMode::WaitingForTakeover { .. }
                        ) {
                        bot_browser::BrowserControlMode::WaitingForTakeover {
                            reason: takeover_reason
                                .clone()
                                .unwrap_or_else(|| status_label.clone()),
                        }
                    } else {
                        raw_mode
                    };
                    let bw = self.ensure_browser_workspace_background(cx);
                    let activate_ui = (is_active_chat_owner
                        || self.active_panel == ActiveWorkspacePanel::Browser)
                        && self.should_activate_bot_session_in_browser_ui(&bw, &session_id, cx);
                    bw.update(cx, |w, wcx| {
                        w.sync_live_bot_session(
                            session_id.clone(),
                            backend,
                            live_sess,
                            (!url.trim().is_empty()).then(|| url.clone()),
                            (!title.trim().is_empty()).then(|| title.clone()),
                            (!uses_native_cef && !png_bytes.is_empty()).then(|| png_bytes.clone()),
                            Some(mode),
                            activate_ui,
                            wcx,
                        );
                        if needs_takeover {
                            // OpenBot `browser-store.ts`: takeover tab is surfaced via
                            // `BrowserTakeoverCard`, so mark it noticed to avoid duplicating
                            // `ConversationBrowserTabNotice`.
                            w.session.noticed_tab_ids.insert(session_id.clone());
                        }
                    });
                }
                let chat_id_opt = owner_chat_id;
                if let Some(chat_id) = chat_id_opt {
                    let owner_thread_id =
                        self.resolve_browser_session_thread_id(chat_id, &session_id, None, cx);
                    if needs_takeover {
                        self.bot_browser
                            .browser_session_threads
                            .insert(session_id.clone(), (chat_id, owner_thread_id.clone()));
                    }
                    // OpenBot design: NEVER spam a chat card on routine page navigation, and
                    // NEVER overwrite an already-completed/cancelled historical takeover card.
                    // Only show/create a `BrowserTakeoverCard` when human takeover is requested,
                    // or refresh an active (non-terminal) takeover card's screenshot/URL.
                    let target_card_id = if needs_takeover {
                        Some(
                            self.stage
                                .read(cx)
                                .next_browser_live_card_id_for_session_in_thread(
                                    chat_id,
                                    owner_thread_id.as_deref(),
                                    &session_id,
                                ),
                        )
                    } else {
                        self.stage
                            .read(cx)
                            .find_active_browser_live_card_id_in_thread(
                                chat_id,
                                owner_thread_id.as_deref(),
                                &session_id,
                            )
                    };
                    if let Some(card_id) = target_card_id {
                        let existing_snapshot =
                            self.stage.read(cx).find_bot_assist_card(&card_id).and_then(
                                |c| match &c.payload {
                                    AssistCardPayload::BrowserLivePreview {
                                        target_url,
                                        page_title,
                                        png_bytes,
                                        status,
                                        reason,
                                        ..
                                    } => Some((
                                        target_url.clone(),
                                        page_title.clone(),
                                        png_bytes.clone(),
                                        *status,
                                        reason.clone(),
                                    )),
                                    _ => None,
                                },
                            );
                        let effective_url = if !url.trim().is_empty()
                            && !url.trim().eq_ignore_ascii_case("about:blank")
                        {
                            url
                        } else if let Some((ref prev_url, _, _, _, _)) = existing_snapshot {
                            if !prev_url.trim().is_empty() {
                                prev_url.clone()
                            } else {
                                url
                            }
                        } else {
                            url
                        };
                        let effective_title = if !title.trim().is_empty() {
                            title
                        } else if let Some((_, ref prev_title, _, _, _)) = existing_snapshot {
                            prev_title.clone()
                        } else {
                            title
                        };
                        let effective_png = if !png_bytes.is_empty() {
                            png_bytes
                        } else if let Some((_, _, ref prev_png, _, _)) = existing_snapshot {
                            prev_png.clone()
                        } else {
                            Vec::new()
                        };
                        let effective_reason = takeover_reason.or_else(|| {
                            existing_snapshot
                                .as_ref()
                                .and_then(|(_, _, _, _, r)| r.clone())
                        });
                        let origin = Self::derive_browser_origin(&effective_url);
                        let card_status = if needs_takeover {
                            AssistCardStatus::AwaitingUser
                        } else {
                            existing_snapshot
                                .as_ref()
                                .map(|(_, _, _, s, _)| *s)
                                .unwrap_or(AssistCardStatus::Completed)
                        };
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let payload = AssistCardPayload::BrowserLivePreview {
                            card_id: card_id.clone(),
                            task_id: session_id.clone(),
                            session_id: session_id.clone(),
                            chat_id: Some(chat_id as i64),
                            origin,
                            target_url: effective_url,
                            page_title: effective_title,
                            status_label,
                            reason: effective_reason,
                            png_bytes: effective_png,
                            status: card_status,
                            status_note: None,
                            created_at_ms: now_ms,
                        };
                        let local_msg_id =
                            self.bot_browser.allocate_local_msg_id(&card_id, chat_id);
                        self.bot_browser
                            .card_threads
                            .insert(card_id.clone(), owner_thread_id.clone());
                        let ts = format_authoritative_timestamp(Some(now_ms));
                        self.stage.update(cx, |st, st_cx| {
                            st.upsert_bot_assist_card_in_thread(
                                chat_id,
                                owner_thread_id.as_deref(),
                                local_msg_id,
                                payload,
                                ts,
                            );
                            st_cx.notify();
                        });
                        self.persist_bot_assist_card_by_id(Some(chat_id), &card_id, cx);
                    }
                }
                if self.preferences.browser.auto_open_agent_pages && !is_floated {
                    let browser_pane =
                        crate::views::openbot::side_panel::SidePanelPaneKind::Browser;
                    if is_active_chat_owner && self.active_panel == ActiveWorkspacePanel::Chats {
                        self.bot_fusion.side_panel.browser_page_tabs_shown = true;
                        if !self.bot_fusion.side_panel.state.open
                            && !self.bot_fusion.side_panel.state.maximized
                        {
                            self.open_unified_side_panel_pane(browser_pane, cx);
                        } else {
                            if !self.bot_fusion.side_panel.open_tabs.contains(&browser_pane)
                                && self.bot_fusion.side_panel.split_bottom_pane
                                    != Some(browser_pane)
                            {
                                self.bot_fusion.side_panel.open_tabs.push(browser_pane);
                            }
                            let browser_pane_visible = self.bot_fusion.side_panel.state.open
                                && (self.bot_fusion.side_panel.active_top_tab == Some(browser_pane)
                                    || self.bot_fusion.side_panel.split_bottom_pane
                                        == Some(browser_pane));
                            if browser_pane_visible {
                                if let Some(ref bw) = self.browser_workspace {
                                    bw.update(cx, |w, wcx| {
                                        w.set_side_panel_preview_active(true, wcx);
                                    });
                                }
                            }
                            self.persist_workspace_tab_session_now(cx);
                        }
                    } else if let Some(ocid) = owner_chat_id {
                        self.hydrate_deferred_chat_into_parked_if_needed(ocid, cx);
                        let parked = self.bot_fusion.side_panel_for_chat_mut(ocid);
                        parked.browser_page_tabs_shown = true;
                        if !parked.state.open && !parked.state.maximized {
                            parked.open_pane(browser_pane);
                        } else if !parked.open_tabs.contains(&browser_pane)
                            && parked.split_bottom_pane != Some(browser_pane)
                        {
                            parked.open_tabs.push(browser_pane);
                        }
                        self.sync_floating_counts_to_sidebar(cx);
                        self.persist_workspace_tab_session_now(cx);
                    }
                }
                self.sync_side_browser_pane_from_workspace(cx);
                cx.notify();
            }
            BrowserAutomationEvent::TakeoverRequested {
                session_id,
                reason,
                takeover_reason,
                ..
            } => {
                if let Some(ref tr) = takeover_reason {
                    self.bot_browser
                        .active_takeover_reasons
                        .insert(session_id.clone(), tr.clone());
                }
                let effective_takeover_reason = takeover_reason.clone().or_else(|| {
                    self.bot_browser
                        .active_takeover_reasons
                        .get(&session_id)
                        .cloned()
                });
                let mut cur_url = String::new();
                let mut cur_title = String::new();
                let mut live_cef_png: Vec<u8> = Vec::new();
                let active_chat_id = resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                );
                let chat_id_opt = self
                    .bot_browser
                    .browser_registry
                    .tab_owner_chat_id(&session_id)
                    .and_then(|c| (c > 0).then_some(c as u64))
                    .or_else(|| Self::extract_chat_id_from_browser_session_id(&session_id))
                    .or_else(|| self.bot_fusion.browser_tab_owner_chat(&session_id))
                    .or(active_chat_id);
                let owner_thread_id = chat_id_opt.and_then(|cid| {
                    self.resolve_browser_session_thread_id(cid, &session_id, None, cx)
                });
                if let Some(cid) = chat_id_opt {
                    self.bot_browser
                        .browser_session_threads
                        .insert(session_id.clone(), (cid, owner_thread_id.clone()));
                }
                let is_active_chat_owner = chat_id_opt.is_none() || chat_id_opt == active_chat_id;
                let is_floated = self
                    .floating_tabs
                    .detached_browser_tab_ids()
                    .contains(&session_id);
                if !is_floated {
                    if let Some(ocid) = chat_id_opt {
                        self.register_browser_tab_for_chat(
                            Some(ocid),
                            session_id.clone(),
                            true,
                            true,
                            cx,
                        );
                    }
                }
                let card_id_opt = chat_id_opt.map(|chat_id| {
                    self.stage
                        .read(cx)
                        .next_browser_live_card_id_for_session_in_thread(
                            chat_id,
                            owner_thread_id.as_deref(),
                            &session_id,
                        )
                });
                let existing_snapshot = card_id_opt.as_deref().and_then(|cid| {
                    self.stage
                        .read(cx)
                        .find_bot_assist_card(cid)
                        .and_then(|c| match &c.payload {
                            AssistCardPayload::BrowserLivePreview {
                                target_url,
                                page_title,
                                png_bytes,
                                ..
                            } => Some((target_url.clone(), page_title.clone(), png_bytes.clone())),
                            _ => None,
                        })
                });
                let existing_has_png = existing_snapshot
                    .as_ref()
                    .is_some_and(|(_, _, png)| !png.is_empty());
                let live_sess_opt = self.bot_browser.browser_registry.get_session(&session_id);
                if let Some(ref live_sess) = live_sess_opt {
                    let backend = live_sess.backend();
                    let uses_native_cef = backend.cef_surface_target().is_some();
                    if let Some((cef_host, cef_tid)) = backend.cef_surface_target() {
                        if let Some(tab) = cef_host.tab(cef_tid) {
                            if !tab.url.trim().is_empty() {
                                cur_url = tab.url;
                            }
                            if !tab.title.trim().is_empty() {
                                cur_title = tab.title;
                            }
                        }
                        if chat_id_opt.is_some() && !existing_has_png {
                            if let Some(sf) = cef_host.tab_surface(cef_tid) {
                                if let Some(frame) = sf.latest() {
                                    if let Ok(png) = frame.to_png_bytes() {
                                        live_cef_png = png;
                                    }
                                }
                            }
                        }
                    }
                    let bw = self.ensure_browser_workspace_background(cx);
                    let activate_ui = (is_active_chat_owner
                        || self.active_panel == ActiveWorkspacePanel::Browser)
                        && self.should_activate_bot_session_in_browser_ui(&bw, &session_id, cx);
                    bw.update(cx, |w, wcx| {
                        w.sync_live_bot_session(
                            session_id.clone(),
                            backend,
                            Arc::clone(live_sess),
                            (!cur_url.trim().is_empty()).then(|| cur_url.clone()),
                            (!cur_title.trim().is_empty()).then(|| cur_title.clone()),
                            (!uses_native_cef && !live_cef_png.is_empty())
                                .then(|| live_cef_png.clone()),
                            Some(bot_browser::BrowserControlMode::WaitingForTakeover {
                                reason: reason.clone(),
                            }),
                            activate_ui,
                            wcx,
                        );
                        w.session.noticed_tab_ids.insert(session_id.clone());
                        if cur_url.trim().is_empty()
                            || cur_url.trim().eq_ignore_ascii_case("about:blank")
                        {
                            if let Some(tab) = w.session.tab_by_id(&session_id) {
                                if !tab.url.trim().is_empty()
                                    && !tab.url.trim().eq_ignore_ascii_case("about:blank")
                                {
                                    cur_url = tab.url.clone();
                                }
                            } else if w.active_session_id == session_id {
                                cur_url = w.current_url.clone();
                            }
                        }
                        if cur_title.trim().is_empty() {
                            if let Some(tab) = w.session.tab_by_id(&session_id) {
                                if !tab.title.trim().is_empty() {
                                    cur_title = tab.title.clone();
                                }
                            } else if w.active_session_id == session_id {
                                cur_title = w.page_title.clone();
                            }
                        }
                    });
                }
                if let (Some(chat_id), Some(card_id)) = (chat_id_opt, card_id_opt) {
                    // Preserve any already-captured screenshot, URL, and title from the preceding
                    // `FrameUpdated` event instead of wiping `png_bytes` to an empty black frame.
                    if let Some((ref prev_url, ref prev_title, ref prev_png)) = existing_snapshot {
                        if (cur_url.trim().is_empty()
                            || cur_url.trim().eq_ignore_ascii_case("about:blank"))
                            && !prev_url.trim().is_empty()
                        {
                            cur_url = prev_url.clone();
                        }
                        if cur_title.trim().is_empty() && !prev_title.trim().is_empty() {
                            cur_title = prev_title.clone();
                        }
                        if live_cef_png.is_empty() && !prev_png.is_empty() {
                            live_cef_png = prev_png.clone();
                        }
                    }
                    let needs_async_capture = live_cef_png.is_empty();
                    let origin = Self::derive_browser_origin(&cur_url);
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let payload = AssistCardPayload::BrowserLivePreview {
                        card_id: card_id.clone(),
                        task_id: session_id.clone(),
                        session_id: session_id.clone(),
                        chat_id: Some(chat_id as i64),
                        origin,
                        target_url: cur_url.clone(),
                        page_title: cur_title.clone(),
                        status_label: "等待中 · 须采取行动".to_string(),
                        reason: Some(reason.clone()),
                        png_bytes: live_cef_png,
                        status: AssistCardStatus::AwaitingUser,
                        status_note: None,
                        created_at_ms: now_ms,
                    };
                    let local_msg_id = self.bot_browser.allocate_local_msg_id(&card_id, chat_id);
                    self.bot_browser
                        .card_threads
                        .insert(card_id.clone(), owner_thread_id.clone());
                    let ts = format_authoritative_timestamp(Some(now_ms));
                    let tr_for_card = effective_takeover_reason.clone();
                    self.stage.update(cx, |st, st_cx| {
                        st.upsert_bot_assist_card_with_takeover_reason_in_thread(
                            chat_id,
                            owner_thread_id.as_deref(),
                            local_msg_id,
                            payload,
                            tr_for_card,
                            ts,
                        );
                        st_cx.notify();
                    });
                    self.persist_bot_assist_card_by_id(Some(chat_id), &card_id, cx);

                    // If no frame was available synchronously yet, capture one asynchronously from
                    // the live backend so the takeover card renders a real page preview.
                    if needs_async_capture {
                        if let Some(live_sess) = live_sess_opt {
                            let runtime = self.client.runtime().handle().clone();
                            let backend = live_sess.backend();
                            let sid_bg = session_id.clone();
                            let reason_bg = reason.clone();
                            cx.spawn(async move |this: WeakEntity<Self>, app: &mut AsyncApp| {
                                let captured = runtime
                                    .spawn(async move {
                                        let mut png = tokio::time::timeout(
                                            std::time::Duration::from_millis(2500),
                                            backend.capture_screenshot(),
                                        )
                                        .await
                                        .ok()
                                        .and_then(|r| r.ok())
                                        .unwrap_or_default();
                                        if png.is_empty() {
                                            tokio::time::sleep(std::time::Duration::from_millis(
                                                300,
                                            ))
                                            .await;
                                            png = tokio::time::timeout(
                                                std::time::Duration::from_millis(2500),
                                                backend.capture_screenshot(),
                                            )
                                            .await
                                            .ok()
                                            .and_then(|r| r.ok())
                                            .unwrap_or_default();
                                        }
                                        let url = tokio::time::timeout(
                                            std::time::Duration::from_millis(800),
                                            backend.current_url(),
                                        )
                                        .await
                                        .ok()
                                        .and_then(|r| r.ok())
                                        .unwrap_or_default();
                                        let title = tokio::time::timeout(
                                            std::time::Duration::from_millis(800),
                                            backend.page_title(),
                                        )
                                        .await
                                        .ok()
                                        .and_then(|r| r.ok())
                                        .unwrap_or_default();
                                        (png, url, title)
                                    })
                                    .await
                                    .ok();
                                if let Some((png, url, title)) = captured {
                                    if !png.is_empty() {
                                        let _ = this.update(app, |shell, cx| {
                                            shell.apply_browser_automation_event(
                                                BrowserAutomationEvent::FrameUpdated {
                                                    session_id: sid_bg,
                                                    url,
                                                    title,
                                                    png_bytes: png,
                                                    status_label: "等待中 · 须采取行动".to_string(),
                                                    needs_takeover: true,
                                                    takeover_reason: Some(reason_bg),
                                                },
                                                cx,
                                            );
                                        });
                                    }
                                }
                            })
                            .detach();
                        }
                    }
                }
                if let Some(ref bw) = self.browser_workspace {
                    let tr_opt = effective_takeover_reason.clone();
                    let sid_for_tr = session_id.clone();
                    bw.update(cx, |w, wcx| {
                        if let Some(tr) = tr_opt {
                            w.set_tab_takeover_reason(&sid_for_tr, Some(tr), wcx);
                        }
                    });
                }
                if self.preferences.browser.auto_open_agent_pages
                    && self.active_panel == ActiveWorkspacePanel::Chats
                {
                    let url_opt = (!cur_url.trim().is_empty()).then_some(cur_url.as_str());
                    self.open_browser_live_preview_in_side_panel(Some(&session_id), url_opt, cx);
                } else {
                    self.sync_side_browser_pane_from_workspace(cx);
                    cx.notify();
                }
            }
            BrowserAutomationEvent::ControlModeChanged { session_id, mode } => {
                if matches!(
                    mode,
                    bot_browser::BrowserControlMode::AiControlling { .. }
                        | bot_browser::BrowserControlMode::Idle
                ) {
                    self.bot_browser.active_takeover_reasons.remove(&session_id);
                    if let Some(ref bw) = self.browser_workspace {
                        let sid_clear = session_id.clone();
                        bw.update(cx, |w, wcx| {
                            w.set_tab_takeover_reason(&sid_clear, None, wcx);
                        });
                    }
                }
                if let Some(live_sess) = self.bot_browser.browser_registry.get_session(&session_id)
                {
                    let backend = live_sess.backend();
                    let bw = self.ensure_browser_workspace_background(cx);
                    let activate_ui =
                        self.should_activate_bot_session_in_browser_ui(&bw, &session_id, cx);
                    bw.update(cx, |w, wcx| {
                        w.sync_live_bot_session(
                            session_id.clone(),
                            backend,
                            live_sess,
                            None,
                            None,
                            None,
                            Some(mode.clone()),
                            activate_ui,
                            wcx,
                        );
                    });
                }
                let cid_u64 = self
                    .bot_browser
                    .browser_registry
                    .tab_owner_chat_id(&session_id)
                    .and_then(|c| (c > 0).then_some(c as u64))
                    .or_else(|| Self::extract_chat_id_from_browser_session_id(&session_id))
                    .or_else(|| self.bot_fusion.browser_tab_owner_chat(&session_id))
                    .or_else(|| {
                        resolve_active_target_chat_id(
                            self.stage.read(cx).active_chat_id,
                            self.sidebar.read(cx).active_chat_id,
                        )
                    });
                let owner_thread_id = cid_u64.and_then(|cid| {
                    self.resolve_browser_session_thread_id(cid, &session_id, None, cx)
                });
                let card_id = cid_u64
                    .and_then(|cid| {
                        self.stage
                            .read(cx)
                            .find_pending_browser_live_card_id_any_in_thread(
                                cid,
                                owner_thread_id.as_deref(),
                                &session_id,
                            )
                    })
                    .unwrap_or_else(|| format!("browser_live_{session_id}"));
                let existing_status = self
                    .stage
                    .read(cx)
                    .find_bot_assist_card(&card_id)
                    .map(|c| c.status());
                if let Some(prev_status) = existing_status {
                    let is_terminal = matches!(
                        prev_status,
                        AssistCardStatus::Completed
                            | AssistCardStatus::SavedAndLoggedIn
                            | AssistCardStatus::Cancelled
                            | AssistCardStatus::Denied
                            | AssistCardStatus::Expired
                    );
                    let next_update: Option<(AssistCardStatus, Option<String>)> = match mode {
                        bot_browser::BrowserControlMode::WaitingForTakeover { reason } => {
                            Some((AssistCardStatus::AwaitingUser, Some(reason)))
                        }
                        bot_browser::BrowserControlMode::UserTakeover { .. } if !is_terminal => {
                            Some((
                                AssistCardStatus::AwaitingUser,
                                Some("正在手动控制浏览器".to_string()),
                            ))
                        }
                        bot_browser::BrowserControlMode::AiControlling { .. }
                        | bot_browser::BrowserControlMode::Idle
                            if !is_terminal =>
                        {
                            Some((AssistCardStatus::Completed, None))
                        }
                        _ => None,
                    };
                    if let Some((new_status, note)) = next_update {
                        let changed = self.stage.update(cx, |st, st_cx| {
                            if st.update_bot_assist_card_status(
                                cid_u64, &card_id, new_status, note, None, None, None,
                            ) {
                                st_cx.notify();
                                true
                            } else {
                                false
                            }
                        });
                        if changed {
                            self.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);
                        }
                    }
                }
                self.sync_side_browser_pane_from_workspace(cx);
                cx.notify();
            }
            BrowserAutomationEvent::StepStarted { session_id, .. } => {
                if let Some(live_sess) = self.bot_browser.browser_registry.get_session(&session_id)
                {
                    let backend = live_sess.backend();
                    let mode = live_sess.control_mode();
                    let bw = self.ensure_browser_workspace_background(cx);
                    let activate_ui =
                        self.should_activate_bot_session_in_browser_ui(&bw, &session_id, cx);
                    bw.update(cx, |w, wcx| {
                        w.sync_live_bot_session(
                            session_id.clone(),
                            backend,
                            live_sess,
                            None,
                            None,
                            None,
                            Some(mode),
                            activate_ui,
                            wcx,
                        );
                    });
                }
                self.sync_side_browser_pane_from_workspace(cx);
                cx.notify();
            }
            BrowserAutomationEvent::StepCompleted {
                session_id, url, ..
            } => {
                if let Some(live_sess) = self.bot_browser.browser_registry.get_session(&session_id)
                {
                    let backend = live_sess.backend();
                    let mode = live_sess.control_mode();
                    let pending_approval =
                        self.has_pending_domain_approval_for_session(&session_id, cx);
                    let safe_url = if pending_approval { None } else { url };
                    let bw = self.ensure_browser_workspace_background(cx);
                    let activate_ui =
                        self.should_activate_bot_session_in_browser_ui(&bw, &session_id, cx);
                    bw.update(cx, |w, wcx| {
                        w.sync_live_bot_session(
                            session_id.clone(),
                            backend,
                            live_sess,
                            safe_url,
                            None,
                            None,
                            Some(mode),
                            activate_ui,
                            wcx,
                        );
                    });
                }
                self.sync_side_browser_pane_from_workspace(cx);
                cx.notify();
            }
            BrowserAutomationEvent::DomainApprovalRequested {
                approval_id,
                subagent_session_id,
                session_id,
                origin,
                host,
                is_loopback,
                display_warning,
            } => {
                let chat_id_opt = self
                    .bot_browser
                    .browser_registry
                    .tab_owner_chat_id(&session_id)
                    .and_then(|c| (c > 0).then_some(c as u64))
                    .or_else(|| Self::extract_chat_id_from_browser_session_id(&session_id))
                    .or_else(|| self.bot_fusion.browser_tab_owner_chat(&session_id))
                    .or_else(|| {
                        resolve_active_target_chat_id(
                            self.stage.read(cx).active_chat_id,
                            self.sidebar.read(cx).active_chat_id,
                        )
                    });
                let thread_id_opt = chat_id_opt.and_then(|cid| {
                    self.resolve_browser_session_thread_id(cid, &session_id, None, cx)
                });
                self.handle_browser_domain_approval_requested_in_thread(
                    chat_id_opt,
                    thread_id_opt,
                    approval_id,
                    subagent_session_id,
                    session_id,
                    origin,
                    host,
                    is_loopback,
                    display_warning,
                    cx,
                );
            }
            BrowserAutomationEvent::DomainApprovalResolved {
                approval_id,
                decision,
                timed_out,
                cancelled,
                ..
            } => {
                self.handle_browser_domain_approval_resolved(
                    approval_id,
                    decision,
                    timed_out,
                    cancelled,
                    cx,
                );
            }
            BrowserAutomationEvent::ActionStatusUpdated {
                session_id,
                label,
                x,
                y,
            } => {
                if let Some(ref bw) = self.browser_workspace {
                    bw.update(cx, |w, wcx| {
                        w.apply_action_status_update(session_id, label, x, y, wcx);
                    });
                }
            }
            BrowserAutomationEvent::TaskSpaceUpdated {
                space_id,
                name,
                status,
                active_session_id,
                tab_session_ids,
                action_label,
            } => {
                let bw = self.ensure_browser_workspace_background(cx);
                bw.update(cx, |w, wcx| {
                    w.apply_task_space_update(
                        space_id,
                        name,
                        status,
                        active_session_id,
                        tab_session_ids,
                        action_label,
                        wcx,
                    );
                });
                self.sync_side_browser_pane_from_workspace(cx);
                cx.notify();
            }
            BrowserAutomationEvent::TabFocused {
                session_id,
                url,
                title,
            } => {
                let bw = self.ensure_browser_workspace_background(cx);
                if let Some(live_sess) = self.bot_browser.browser_registry.get_session(&session_id)
                {
                    let backend = live_sess.backend();
                    let mode = live_sess.control_mode();
                    bw.update(cx, |w, wcx| {
                        w.sync_live_bot_session(
                            session_id.clone(),
                            backend,
                            live_sess,
                            url.clone(),
                            title.clone(),
                            None,
                            Some(mode),
                            true,
                            wcx,
                        );
                    });
                } else {
                    bw.update(cx, |w, wcx| {
                        let _ = w.activate_tab(&session_id, wcx);
                    });
                }
                let owner_cid = self
                    .bot_browser
                    .browser_registry
                    .tab_owner_chat_id(&session_id)
                    .filter(|&c| c > 0)
                    .map(|c| c as u64)
                    .or_else(|| self.ensure_active_side_panel_chat_bound(cx));
                let bot_visible = self
                    .bot_browser
                    .browser_registry
                    .tab_visibility(&session_id)
                    .map(|s| s.bot_visible)
                    .unwrap_or_else(|| {
                        crate::views::browser::BrowserWorkspace::is_agent_tab_session_id(
                            &session_id,
                        )
                    });
                if !self
                    .floating_tabs
                    .detached_browser_tab_ids()
                    .contains(&session_id)
                {
                    self.register_browser_tab_for_chat(
                        owner_cid,
                        session_id.clone(),
                        true,
                        bot_visible,
                        cx,
                    );
                }
                self.sync_side_browser_pane_from_workspace(cx);
                cx.notify();
            }
            BrowserAutomationEvent::StepFailed { .. }
            | BrowserAutomationEvent::TraceCompleted { .. }
            | BrowserAutomationEvent::ScriptDistilled { .. } => {}
        }
    }

    pub fn has_pending_domain_approval_for_session(
        &self,
        session_id: &str,
        cx: &Context<Self>,
    ) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        if self
            .bot_browser
            .pending_domain_approvals
            .values()
            .any(|card| card.browser_session_id == sid)
        {
            return true;
        }
        if self
            .bot_browser
            .browser_registry
            .has_pending_origin_approval(sid)
        {
            return true;
        }
        self.browser_workspace
            .as_ref()
            .is_some_and(|bw| bw.read(cx).has_pending_domain_approval_for_session(sid))
    }

    /// Opens the synchronized Right Side Panel directly in native live interactive browser mode,
    /// attached to `session_id` (or the active bot/browser session).
    pub fn open_browser_live_preview_in_side_panel(
        &mut self,
        session_id: Option<&str>,
        target_url: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.open_browser_live_preview_in_side_panel_with_options(
            session_id, target_url, true, cx,
        );
    }

    /// Opens the synchronized Right Side Panel for `session_id`.
    ///
    /// When `allow_navigation` is `false` — OR whenever `session_id` has a pending domain
    /// allowlist approval — this method NEVER loads `target_url`, NEVER opens a default Google
    /// page, and NEVER steals a user tab; it only attaches an existing approved session or
    /// activates a blank (`about:blank`) placeholder tab until the user explicitly approves.
    pub fn open_browser_live_preview_in_side_panel_with_options(
        &mut self,
        session_id: Option<&str>,
        target_url: Option<&str>,
        allow_navigation: bool,
        cx: &mut Context<Self>,
    ) {
        let active_cid = self.ensure_active_side_panel_chat_bound(cx);
        let bw = self.ensure_browser_workspace_background(cx);
        let requested_sid = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                self.bot_browser
                    .browser_registry
                    .active_session_id_for_chat(active_cid.map(|c| c as i64))
            });

        let pending_approval_for_sid = requested_sid
            .as_deref()
            .is_some_and(|sid| self.has_pending_domain_approval_for_session(sid, cx));
        let effective_allow_navigation = allow_navigation && !pending_approval_for_sid;
        let effective_target_url = if effective_allow_navigation {
            target_url.map(str::trim).filter(|u| !u.is_empty())
        } else {
            None
        };

        if let Some(ref sid) = requested_sid {
            if let Some(live_sess) = self.bot_browser.browser_registry.get_session(sid) {
                let backend = live_sess.backend();
                let mode = live_sess.control_mode();
                bw.update(cx, |w, wcx| {
                    w.attach_live_bot_session(
                        sid.clone(),
                        backend,
                        live_sess,
                        effective_target_url.map(ToString::to_string),
                        None,
                        None,
                        Some(mode),
                        wcx,
                    );
                });
            } else if !effective_allow_navigation {
                bw.update(cx, |w, wcx| {
                    w.ensure_pending_bot_tab_blank(sid, wcx);
                });
            } else {
                let bound_cef = bw.update(cx, |w, wcx| {
                    w.bind_live_cef_tab_for_session(sid, effective_target_url, true, wcx)
                });
                if let Some((live_sess, live_url, live_title)) = bound_cef {
                    let backend = live_sess.backend();
                    let mode = live_sess.control_mode();
                    let effective_url =
                        live_url.or_else(|| effective_target_url.map(ToString::to_string));
                    bw.update(cx, |w, wcx| {
                        w.attach_live_bot_session(
                            sid.clone(),
                            backend,
                            live_sess,
                            effective_url,
                            live_title,
                            None,
                            Some(mode),
                            wcx,
                        );
                    });
                } else {
                    bw.update(cx, |w, wcx| {
                        if !w.activate_tab(sid, wcx) {
                            if w.active_engine != crate::views::browser::BrowserEngineKind::WkWebView
                                && !(w.active_engine
                                    == crate::views::browser::BrowserEngineKind::CefEngine
                                    && w.cef_host().is_installed())
                            {
                                w.ensure_cdp_backend_ready(wcx);
                            }
                            if let Some(u) = effective_target_url {
                                w.navigate(u, wcx);
                            }
                        }
                    });
                }
            }
        } else if effective_allow_navigation {
            bw.update(cx, |w, wcx| {
                if w.active_engine != crate::views::browser::BrowserEngineKind::WkWebView
                    && !(w.active_engine == crate::views::browser::BrowserEngineKind::CefEngine
                        && w.cef_host().is_installed())
                {
                    w.ensure_cdp_backend_ready(wcx);
                }
                if let Some(u) = effective_target_url {
                    let _ = w.open_new_tab(Some(u), None, false, None, wcx);
                } else if self.bot_fusion.side_panel.browser_tab_ids.is_empty() {
                    let _ = w.open_new_tab(None, None, false, None, wcx);
                }
            });
        }

        let resolved_tid = requested_sid.or_else(|| bw.read(cx).session.active_tab_id.clone());
        if let Some(tid) = resolved_tid {
            if !self.floating_tabs.detached_browser_tab_ids().contains(&tid) {
                let is_bot_auto = self
                    .bot_browser
                    .browser_registry
                    .tab_visibility(&tid)
                    .map(|s| s.bot_visible)
                    .unwrap_or_else(|| {
                        tid.starts_with("btab_")
                            || tid.starts_with("atab_")
                            || tid.starts_with("local_chat_")
                            || tid.starts_with("local_group_")
                    });
                self.register_browser_tab_for_chat(active_cid, tid, true, is_bot_auto, cx);
            }
        }
        self.bot_fusion.side_panel.browser_page_tabs_shown = true;
        self.open_unified_side_panel_pane(
            crate::views::openbot::side_panel::SidePanelPaneKind::Browser,
            cx,
        );
        bw.update(cx, |w, wcx| {
            w.session.page_tabs_shown = true;
            w.set_side_panel_preview_active(true, wcx);
        });
        self.sync_side_browser_pane_from_workspace(cx);
        cx.notify();
    }

    /// Applies a `BotBrowserEvent` strictly to the local `ConversationStage` transcript without MTProto leakage.
    pub fn apply_bot_browser_event(&mut self, event: BotBrowserEvent, cx: &mut Context<Self>) {
        match event {
            BotBrowserEvent::UpsertCard(payload) => {
                let card_id = payload.card_id().to_string();
                let is_subagent_session = self
                    .bot_browser
                    .active_browser_subagent_sessions
                    .contains(payload.session_id())
                    || self
                        .bot_browser
                        .local_fabushi
                        .as_ref()
                        .is_some_and(|h| h.browser_subagent_only_mode());
                if crate::views::stage::cards::should_suppress_legacy_card_in_subagent_session(
                    &payload,
                    is_subagent_session,
                ) {
                    let chat_id_opt =
                        self.resolve_bot_card_chat_id(&card_id, payload.chat_id(), cx);
                    let sid = payload.session_id().to_string();
                    let reason = match &payload {
                        AssistCardPayload::ClickCaptcha {
                            origin,
                            instruction,
                            ..
                        } => bot_browser::TakeoverReason::Captcha {
                            origin: origin.clone(),
                            signal: instruction.clone(),
                        },
                        AssistCardPayload::QrLogin { origin, .. } => {
                            let vault_available = self
                                .bot_browser
                                .orchestrator
                                .as_ref()
                                .and_then(|o| o.vault().list_for_origin(origin).ok())
                                .is_some_and(|list| !list.is_empty());
                            bot_browser::TakeoverReason::Login {
                                origin: origin.clone(),
                                signal: "qr_login".to_string(),
                                vault_available,
                            }
                        }
                        _ => unreachable!(),
                    };
                    let owner_thread_id = chat_id_opt.and_then(|cid| {
                        self.resolve_browser_session_thread_id(cid, &sid, None, cx)
                    });
                    self.handle_browser_structured_takeover_requested_in_thread(
                        chat_id_opt,
                        owner_thread_id,
                        None,
                        sid,
                        reason,
                        cx,
                    );
                    return;
                }
                let Some(chat_id) = self.resolve_bot_card_chat_id(&card_id, payload.chat_id(), cx)
                else {
                    return;
                };
                let sid_for_thread = payload.session_id().to_string();
                let owner_thread_id =
                    self.resolve_browser_session_thread_id(chat_id, &sid_for_thread, None, cx);
                let local_msg_id = self.bot_browser.allocate_local_msg_id(&card_id, chat_id);
                self.bot_browser
                    .card_threads
                    .insert(card_id.clone(), owner_thread_id.clone());
                let ts =
                    format_authoritative_timestamp(Some(chrono::Utc::now().timestamp_millis()));
                self.stage.update(cx, |st, st_cx| {
                    st.upsert_bot_assist_card_in_thread(
                        chat_id,
                        owner_thread_id.as_deref(),
                        local_msg_id,
                        payload,
                        ts,
                    );
                    st_cx.notify();
                });
                self.persist_bot_assist_card_by_id(Some(chat_id), &card_id, cx);
                cx.notify();
            }
            BotBrowserEvent::UpdateCardStatus {
                card_id,
                chat_id,
                status,
                status_note,
                saved_credential_id,
                saved_account_hint,
                redirected_url,
            } => {
                let cid_u64 = self.resolve_bot_card_chat_id(&card_id, chat_id, cx);
                let updated = self.stage.update(cx, |st, st_cx| {
                    let changed = st.update_bot_assist_card_status(
                        cid_u64,
                        &card_id,
                        status,
                        status_note,
                        saved_credential_id,
                        saved_account_hint,
                        redirected_url,
                    );
                    if changed {
                        st_cx.notify();
                    }
                    changed
                });
                if updated {
                    self.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);
                }
                if status == AssistCardStatus::Completed {
                    if let Some(AssistCardPayload::QrLogin { session_id, .. }) = self
                        .bot_browser
                        .orchestrator
                        .as_ref()
                        .and_then(|o| o.get_card(&card_id))
                    {
                        self.push_browser_cookies_for_session_if_unlocked(Some(session_id), cx);
                    }
                }
                if updated {
                    cx.notify();
                }
            }
            BotBrowserEvent::RefreshQrImage {
                card_id,
                chat_id,
                png_bytes,
                countdown_secs,
                poll_attempt,
            } => {
                let cid_u64 = self.resolve_bot_card_chat_id(&card_id, chat_id, cx);
                let updated = self.stage.update(cx, |st, st_cx| {
                    let changed = st.refresh_bot_assist_qr(
                        cid_u64,
                        &card_id,
                        png_bytes,
                        countdown_secs,
                        poll_attempt,
                    );
                    if changed {
                        st_cx.notify();
                    }
                    changed
                });
                if updated {
                    self.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);
                    cx.notify();
                }
            }
            BotBrowserEvent::TaskWakeupTriggered(wakeup) => {
                if !self.is_authenticated || self.session_sync.user_id.is_none() {
                    return;
                }
                let lang = self.active_lang_id();
                let msg = format!(
                    "{} ({})",
                    tr_str(
                        lang,
                        "已保存并自动填充登录，正在唤醒 Bot 续跑任务",
                        "Credentials saved & auto-filled; resuming bot task",
                    ),
                    wakeup.origin
                );
                let explicit_cid = wakeup
                    .chat_id
                    .and_then(|c| u64::try_from(c).ok())
                    .filter(|&c| c > 0);
                let cid_opt = explicit_cid.or_else(|| {
                    resolve_active_target_chat_id(
                        self.stage.read(cx).active_chat_id,
                        self.sidebar.read(cx).active_chat_id,
                    )
                    .filter(|&cid| self.resolve_fabushi_bot_target(cid, cx).is_some())
                });
                if let Some(cid) = cid_opt {
                    let in_origin_chat = self.active_panel == ActiveWorkspacePanel::Chats
                        && !(self.theme_state.palette.is_apple_style()
                            && self.sidebar.read(cx).is_plus_menu_open)
                        && self.stage.read(cx).active_chat_id == Some(cid);
                    if in_origin_chat {
                        self.show_chat_toast(cid, msg, 3200, cx);
                    }
                    let chat_exists = self.stage.read(cx).active_chat_id == Some(cid)
                        || self.sidebar.read(cx).dialogs.iter().any(|d| d.id == cid);
                    if chat_exists && self.can_run_local_fabushi_turn(cx) {
                        if let Some(target) = self.resolve_fabushi_bot_target(cid, cx) {
                            self.spawn_local_fabushi_turn(
                                cid,
                                target,
                                Some(wakeup.session_id),
                                "安全凭据已完成本地填充，请继续原任务".to_string(),
                                cx,
                            );
                        }
                    }
                } else if self.active_panel == ActiveWorkspacePanel::Chats
                    && !(self.theme_state.palette.is_apple_style()
                        && self.sidebar.read(cx).is_plus_menu_open)
                {
                    self.show_non_chat_toast(msg, 3200, cx);
                }
                cx.notify();
            }
            BotBrowserEvent::SidecarRestarted {
                session_id,
                restart_count,
                restored_url,
            } => {
                eprintln!(
                    "[BotBrowser] Browser engine sidecar restarted (session={session_id}, count={restart_count}, restored_url={restored_url:?})"
                );
            }
        }
    }

    /// Dispatches a user interaction from any of the 4 Bot Assist cards strictly in-process.
    pub fn handle_bot_assist_card_action(
        &mut self,
        action: BotAssistCardAction,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id();
        let runtime = self.client.runtime().clone();
        match action {
            BotAssistCardAction::FocusLoginField { .. }
            | BotAssistCardAction::ToggleShowPassword { .. }
            | BotAssistCardAction::ToggleAutoReuse { .. }
            | BotAssistCardAction::ClickCaptchaPoint { .. }
            | BotAssistCardAction::ResetCaptchaClicks { .. }
            | BotAssistCardAction::ToggleSubagentActivityExpanded { .. }
            | BotAssistCardAction::SetDomainApprovalDenyNote { .. } => {}
            BotAssistCardAction::SubmitLogin { card_id } => {
                let cid_u64 = self.resolve_bot_card_chat_id(&card_id, None, cx);
                let sub_res = self.stage.update(cx, |st, st_cx| {
                    let res = st.take_bot_card_login_submission(&card_id);
                    st_cx.notify();
                    res
                });
                let submission = match sub_res {
                    Ok(sub) => sub,
                    Err(err_msg) => {
                        if let Some(cid) = cid_u64.filter(|&c| c != 0) {
                            if self.stage.read(cx).active_chat_id == Some(cid) {
                                self.show_chat_toast(cid, err_msg, 2400, cx);
                            }
                        } else {
                            self.show_non_chat_toast(err_msg, 2400, cx);
                        }
                        cx.notify();
                        return;
                    }
                };
                let Some(orch) = self.bot_browser.orchestrator.clone() else {
                    let msg = tr_str(
                        lang,
                        "本地安全浏览器服务未初始化",
                        "Local bot browser orchestrator unavailable",
                    );
                    if let Some(cid) = cid_u64.filter(|&c| c != 0) {
                        if self.stage.read(cx).active_chat_id == Some(cid) {
                            self.show_chat_toast(cid, msg, 2600, cx);
                        }
                    } else {
                        self.show_non_chat_toast(msg, 2600, cx);
                    }
                    cx.notify();
                    return;
                };
                let captured_auth_gen = self.session_sync.auth_generation;
                let captured_panel = self.active_panel;
                let captured_plus_open = self.sidebar.read(cx).is_plus_menu_open;
                let card_id_for_ui = card_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let res = runtime
                        .spawn(async move { orch.submit_login_card(submission).await })
                        .await
                        .map_err(|e| BotBrowserError::Io(format!("task join error: {e}")))
                        .and_then(|inner| inner);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.is_authenticated
                            || shell.session_sync.auth_generation != captured_auth_gen
                        {
                            return;
                        }
                        let cur_active = resolve_active_target_chat_id(
                            shell.stage.read(cx).active_chat_id,
                            shell.sidebar.read(cx).active_chat_id,
                        );
                        let same_non_chat_context = shell.active_panel == captured_panel
                            && cur_active.is_none()
                            && shell.sidebar.read(cx).is_plus_menu_open == captured_plus_open;
                        match res {
                            Ok(outcome) => {
                                let saved_cred_id = outcome.credential_id.clone();
                                shell.stage.update(cx, |st, st_cx| {
                                    st.update_bot_assist_card_status(
                                        cid_u64,
                                        &card_id_for_ui,
                                        AssistCardStatus::SavedAndLoggedIn,
                                        None,
                                        Some(saved_cred_id.clone()),
                                        Some(outcome.account_hint.clone()),
                                        None,
                                    );
                                    st_cx.notify();
                                });
                                shell.persist_bot_assist_card_by_id(cid_u64, &card_id_for_ui, cx);
                                shell.push_password_item_to_vault_if_unlocked(saved_cred_id, cx);
                                let note = if outcome.resumed_timed_out_task {
                                    tr_str(
                                        shell.active_lang_id(),
                                        "已保存凭据并自动续跑原任务",
                                        "Saved & resumed previous task",
                                    )
                                } else {
                                    tr_str(
                                        shell.active_lang_id(),
                                        "登录凭据已加密保存至本地安全库",
                                        "Credentials encrypted & saved locally",
                                    )
                                };
                                if let Some(cid) = cid_u64.filter(|&c| c != 0) {
                                    let in_origin_chat = shell.active_panel
                                        == ActiveWorkspacePanel::Chats
                                        && !(shell.theme_state.palette.is_apple_style()
                                            && shell.sidebar.read(cx).is_plus_menu_open)
                                        && shell.stage.read(cx).active_chat_id == Some(cid);
                                    if in_origin_chat {
                                        shell.show_chat_toast(cid, note, 2600, cx);
                                    }
                                } else if same_non_chat_context {
                                    shell.show_non_chat_toast(note, 2600, cx);
                                }
                            }
                            Err(e) => {
                                let err_toast = format!("Vault login error: {e}");
                                if let Some(cid) = cid_u64.filter(|&c| c != 0) {
                                    let in_origin_chat = shell.active_panel
                                        == ActiveWorkspacePanel::Chats
                                        && !(shell.theme_state.palette.is_apple_style()
                                            && shell.sidebar.read(cx).is_plus_menu_open)
                                        && shell.stage.read(cx).active_chat_id == Some(cid);
                                    if in_origin_chat {
                                        shell.show_chat_toast(cid, err_toast, 3200, cx);
                                    }
                                } else if same_non_chat_context {
                                    shell.show_non_chat_toast(err_toast, 3200, cx);
                                }
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            BotAssistCardAction::ApproveReuse { card_id, approved } => {
                let Some(orch) = self.bot_browser.orchestrator.clone() else {
                    return;
                };
                let cid_u64 = self.resolve_bot_card_chat_id(&card_id, None, cx);
                let next_local_status = if approved {
                    AssistCardStatus::ApprovedAndFilling
                } else {
                    AssistCardStatus::Denied
                };
                self.stage.update(cx, |st, st_cx| {
                    st.update_bot_assist_card_status(
                        cid_u64,
                        &card_id,
                        next_local_status,
                        None,
                        None,
                        None,
                        None,
                    );
                    st_cx.notify();
                });
                self.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);
                let captured_auth_gen = self.session_sync.auth_generation;
                let captured_panel = self.active_panel;
                let captured_plus_open = self.sidebar.read(cx).is_plus_menu_open;
                let card_id_req = card_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let res = runtime
                        .spawn(async move { orch.approve_reuse_card(&card_id_req, approved).await })
                        .await
                        .map_err(|e| BotBrowserError::Io(format!("task join error: {e}")))
                        .and_then(|inner| inner);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.is_authenticated
                            || shell.session_sync.auth_generation != captured_auth_gen
                        {
                            return;
                        }
                        match res {
                            Ok(outcome) => {
                                let final_status = if outcome.approved {
                                    AssistCardStatus::Completed
                                } else {
                                    AssistCardStatus::Denied
                                };
                                shell.stage.update(cx, |st, st_cx| {
                                    st.update_bot_assist_card_status(
                                        cid_u64,
                                        &card_id,
                                        final_status,
                                        None,
                                        None,
                                        None,
                                        None,
                                    );
                                    st_cx.notify();
                                });
                                shell.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);
                            }
                            Err(e) => {
                                let err_toast = format!("Reuse approval failed: {e}");
                                if let Some(cid) = cid_u64.filter(|&c| c != 0) {
                                    let in_origin_chat = shell.active_panel
                                        == ActiveWorkspacePanel::Chats
                                        && !(shell.theme_state.palette.is_apple_style()
                                            && shell.sidebar.read(cx).is_plus_menu_open)
                                        && shell.stage.read(cx).active_chat_id == Some(cid);
                                    if in_origin_chat {
                                        shell.show_chat_toast(cid, err_toast, 2800, cx);
                                    }
                                } else {
                                    let cur_active = resolve_active_target_chat_id(
                                        shell.stage.read(cx).active_chat_id,
                                        shell.sidebar.read(cx).active_chat_id,
                                    );
                                    if shell.active_panel == captured_panel
                                        && cur_active.is_none()
                                        && shell.sidebar.read(cx).is_plus_menu_open
                                            == captured_plus_open
                                    {
                                        shell.show_non_chat_toast(err_toast, 2800, cx);
                                    }
                                }
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            BotAssistCardAction::SubmitCaptchaClicks { card_id } => {
                let cid_u64 = self.resolve_bot_card_chat_id(&card_id, None, cx);
                let points = self
                    .stage
                    .read(cx)
                    .bot_assist_click_drafts
                    .get(&card_id)
                    .map(|d| d.points.clone())
                    .unwrap_or_default();
                if points.is_empty() {
                    let msg = tr_str(
                        lang,
                        "请先在验证图上点击目标位置",
                        "Click target points first",
                    );
                    if let Some(cid) = cid_u64.filter(|&c| c != 0) {
                        if self.stage.read(cx).active_chat_id == Some(cid) {
                            self.show_chat_toast(cid, msg, 2200, cx);
                        }
                    } else {
                        self.show_non_chat_toast(msg, 2200, cx);
                    }
                    cx.notify();
                    return;
                }
                let Some(orch) = self.bot_browser.orchestrator.clone() else {
                    return;
                };
                let captured_auth_gen = self.session_sync.auth_generation;
                let captured_panel = self.active_panel;
                let captured_plus_open = self.sidebar.read(cx).is_plus_menu_open;
                let card_id_req = card_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let res = runtime
                        .spawn(async move { orch.submit_click_captcha(&card_id_req, points).await })
                        .await
                        .map_err(|e| BotBrowserError::Io(format!("task join error: {e}")))
                        .and_then(|inner| inner);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.is_authenticated
                            || shell.session_sync.auth_generation != captured_auth_gen
                        {
                            return;
                        }
                        match res {
                            Ok(_) => {
                                shell.stage.update(cx, |st, st_cx| {
                                    st.update_bot_assist_card_status(
                                        cid_u64,
                                        &card_id,
                                        AssistCardStatus::Completed,
                                        None,
                                        None,
                                        None,
                                        None,
                                    );
                                    st_cx.notify();
                                });
                                shell.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);
                            }
                            Err(e) => {
                                let err_toast = format!("Click captcha failed: {e}");
                                if let Some(cid) = cid_u64.filter(|&c| c != 0) {
                                    let in_origin_chat = shell.active_panel
                                        == ActiveWorkspacePanel::Chats
                                        && !(shell.theme_state.palette.is_apple_style()
                                            && shell.sidebar.read(cx).is_plus_menu_open)
                                        && shell.stage.read(cx).active_chat_id == Some(cid);
                                    if in_origin_chat {
                                        shell.show_chat_toast(cid, err_toast, 2800, cx);
                                    }
                                } else {
                                    let cur_active = resolve_active_target_chat_id(
                                        shell.stage.read(cx).active_chat_id,
                                        shell.sidebar.read(cx).active_chat_id,
                                    );
                                    if shell.active_panel == captured_panel
                                        && cur_active.is_none()
                                        && shell.sidebar.read(cx).is_plus_menu_open
                                            == captured_plus_open
                                    {
                                        shell.show_non_chat_toast(err_toast, 2800, cx);
                                    }
                                }
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            BotAssistCardAction::CancelCard { card_id } => {
                let cid_u64 = self.resolve_bot_card_chat_id(&card_id, None, cx);
                self.stage.update(cx, |st, st_cx| {
                    st.update_bot_assist_card_status(
                        cid_u64,
                        &card_id,
                        AssistCardStatus::Cancelled,
                        None,
                        None,
                        None,
                        None,
                    );
                    st_cx.notify();
                });
                self.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);
                if let Some(orch) = self.bot_browser.orchestrator.clone() {
                    let card_id_req = card_id.clone();
                    cx.spawn(async move |_: WeakEntity<Self>, _: &mut AsyncApp| {
                        let _ = runtime
                            .spawn(async move { orch.cancel_card(&card_id_req).await })
                            .await;
                    })
                    .detach();
                }
            }
            BotAssistCardAction::OpenBrowserPreview {
                session_id,
                target_url,
                ..
            } => {
                let sid_opt = (!session_id.trim().is_empty()).then_some(session_id.as_str());
                let url_opt = (!target_url.trim().is_empty()).then_some(target_url.as_str());
                self.open_browser_live_preview_in_side_panel(sid_opt, url_opt, cx);
            }
            BotAssistCardAction::CompleteBrowserTakeover {
                card_id,
                session_id,
            } => {
                self.complete_browser_takeover_and_resume(Some(card_id), session_id, None, cx);
            }
            BotAssistCardAction::CancelBrowserTakeover {
                card_id,
                session_id,
            } => {
                self.cancel_browser_takeover_session(Some(card_id), session_id, cx);
            }
            BotAssistCardAction::OpenConnectorPage { app_id, .. } => {
                self.open_marketplace_app_detail(app_id, cx);
            }
            BotAssistCardAction::RefreshOrReauthConnector { card_id, app_id } => {
                self.handle_connector_card_quick_reauth(card_id, app_id, cx);
            }
            BotAssistCardAction::ExportSubagentDownload {
                card_id,
                sandbox_path,
                file_name,
            } => {
                let target_dir = self
                    .browser_workspace
                    .as_ref()
                    .map(|bw| bw.read(cx).cef_host.downloads_dir())
                    .unwrap_or_else(|| {
                        crate::views::drawer::downloads_manager::resolve_default_downloads_dir(
                            &self.app_root_dir,
                        )
                    });
                let activity_card = self
                    .bot_browser
                    .subagent_activity_cards
                    .values()
                    .find(|a| a.card_id == card_id)
                    .cloned()
                    .or_else(|| self.stage.read(cx).find_subagent_activity_card(&card_id));
                let export_res = match activity_card {
                    None => {
                        Err("安全拦截：未找到对应的浏览器子代理活动卡片，已拒绝导出".to_string())
                    }
                    Some(act) => {
                        let registered_item = act
                            .downloads
                            .iter()
                            .find(|d| d.sandbox_path == sandbox_path)
                            .cloned();
                        let sandbox_downloads_dir = self
                            .bot_browser
                            .orchestrator
                            .as_ref()
                            .and_then(|o| o.session_sandbox(&act.browser_session_id))
                            .map(|sb| sb.downloads_dir());
                        match (registered_item, sandbox_downloads_dir) {
                            (Some(mut item), Some(downloads_root)) => {
                                if item.file_name.trim().is_empty() {
                                    item.file_name = file_name.clone();
                                }
                                crate::views::stage::cards::export_sandbox_download_to_dir_checked(
                                    &item,
                                    Some(&downloads_root),
                                    &target_dir,
                                )
                            }
                            (None, _) => {
                                Err("安全拦截：目标下载项未登记在该子代理会话记录中，已拒绝导出"
                                    .to_string())
                            }
                            (_, None) => Err(
                                "安全拦截：该子代理会话隔离下载沙盒未就绪或已销毁，已拒绝导出"
                                    .to_string(),
                            ),
                        }
                    }
                };
                match export_res {
                    Ok(saved_path) => {
                        for act in self.bot_browser.subagent_activity_cards.values_mut() {
                            if act.card_id == card_id {
                                act.mark_download_exported(&sandbox_path);
                            }
                        }
                        self.stage.update(cx, |st, st_cx| {
                            if st.mark_subagent_download_exported(&card_id, &sandbox_path) {
                                st_cx.notify();
                            }
                        });
                        self.persist_bot_assist_card_by_id(None, &card_id, cx);
                        let msg = if self.active_lang_id().starts_with("zh") {
                            format!("已保存到下载目录：{}", saved_path.display())
                        } else {
                            format!("Saved to Downloads: {}", saved_path.display())
                        };
                        self.show_non_chat_toast(msg, 2800, cx);
                    }
                    Err(err) => {
                        self.show_non_chat_toast(err, 3200, cx);
                    }
                }
                cx.notify();
            }
            BotAssistCardAction::ResolveDomainApproval {
                card_id,
                approval_id,
                decision,
            } => {
                let effective_decision = self.stage.update(cx, |st, _| {
                    st.try_resolve_domain_approval_guard(&card_id, decision)
                });
                let effective_decision = match effective_decision {
                    Ok(d) => d,
                    Err(guard_msg) => {
                        self.schedule_domain_approval_guard_tick(cx);
                        self.show_non_chat_toast(guard_msg, 1800, cx);
                        return;
                    }
                };
                let res = if let Some(ref host) = self.bot_browser.local_fabushi {
                    host.resolve_browser_origin_approval(&approval_id, effective_decision.clone())
                } else {
                    Err("本地 Fabushi 代理未就绪".to_string())
                };
                match res {
                    Ok(meta) => {
                        let resolved_card = self
                            .bot_browser
                            .pending_domain_approvals
                            .remove(&approval_id)
                            .unwrap_or_else(|| {
                                crate::views::stage::cards::BrowserDomainApprovalCard::new(
                                    meta.approval_id,
                                    meta.subagent_session_id,
                                    meta.browser_session_id,
                                    meta.origin,
                                    meta.host,
                                    meta.is_loopback,
                                    meta.display_warning,
                                )
                            });
                        self.finalize_resolved_domain_approval_ui(
                            resolved_card,
                            &effective_decision,
                            true,
                            cx,
                        );
                    }
                    Err(err) => {
                        let lower = err.to_ascii_lowercase();
                        let stale_or_missing = lower.contains("not found")
                            || lower.contains("already resolved")
                            || lower.contains("was cancelled");
                        let fallback_card = if stale_or_missing {
                            self.bot_browser
                                .pending_domain_approvals
                                .remove(&approval_id)
                                .or_else(|| {
                                    self.stage
                                        .read(cx)
                                        .find_bot_assist_card(&card_id)
                                        .and_then(|m| match m.subagent_card.as_ref() {
                                            Some(
                                                crate::views::stage::cards::BotAssistCard::BrowserDomainApproval(
                                                    c,
                                                ),
                                            ) => Some(c.clone()),
                                            _ => None,
                                        })
                                })
                        } else {
                            None
                        };
                        if let Some(card) = fallback_card {
                            if matches!(
                                effective_decision,
                                fabushi_agent::hermes::browser_session::OriginApprovalDecision::AllowOnce
                            ) {
                                if let Some(sess) = self
                                    .bot_browser
                                    .browser_registry
                                    .get_session(&card.browser_session_id)
                                {
                                    sess.allow_session_origin(&card.origin);
                                }
                                if let Some(ref orch) = self.bot_browser.orchestrator {
                                    orch.allow_session_origin(
                                        &card.browser_session_id,
                                        &card.origin,
                                    );
                                }
                            }
                            let host_label = card.host.clone();
                            self.finalize_resolved_domain_approval_ui(
                                card,
                                &effective_decision,
                                true,
                                cx,
                            );
                            let is_zh = self.active_lang_id().starts_with("zh");
                            let msg = match &effective_decision {
                                fabushi_agent::hermes::browser_session::OriginApprovalDecision::AllowAlways => {
                                    if is_zh {
                                        format!(
                                            "已将 {host_label} 永久加入域名白名单（原任务已结束，发送「继续」即可重新加载）"
                                        )
                                    } else {
                                        format!(
                                            "Added {host_label} to permanent domain allowlist (previous task ended; send 'continue' to reload)."
                                        )
                                    }
                                }
                                fabushi_agent::hermes::browser_session::OriginApprovalDecision::AllowOnce => {
                                    if is_zh {
                                        format!(
                                            "已允许访问 {host_label}（原任务已结束，发送「继续」即可重试）"
                                        )
                                    } else {
                                        format!(
                                            "Allowed {host_label} for this session (previous task ended; send 'continue' to retry)."
                                        )
                                    }
                                }
                                fabushi_agent::hermes::browser_session::OriginApprovalDecision::Deny { .. } => {
                                    if is_zh {
                                        "已拒绝访问此域名".to_string()
                                    } else {
                                        "Domain access denied".to_string()
                                    }
                                }
                            };
                            self.show_non_chat_toast(msg, 3000, cx);
                        } else {
                            self.show_non_chat_toast(err, 2800, cx);
                        }
                    }
                }
            }
            BotAssistCardAction::FillFromCredentialVault {
                card_id,
                session_id,
                origin,
            } => {
                let is_zh = self.active_lang_id().starts_with("zh");
                let Some(orch) = self.bot_browser.orchestrator.clone() else {
                    self.show_non_chat_toast(
                        if is_zh {
                            "本地密码库尚未初始化，请先在右侧实时浏览器直接登录。"
                        } else {
                            "Local credential vault is not initialized yet."
                        }
                        .to_string(),
                        2800,
                        cx,
                    );
                    return;
                };
                let cid_u64 = self.resolve_bot_card_chat_id(&card_id, None, cx);
                let sid_req = session_id.clone();
                let origin_req = origin.clone();
                let task_id_req = format!("vault_assist_{card_id}");
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let result = runtime
                        .spawn(async move {
                            let creds = orch.vault().list_for_origin(&origin_req)?;
                            let Some(meta) = creds.into_iter().next() else {
                                return Err(BotBrowserError::CredentialNotFound(origin_req));
                            };
                            let selectors = bot_browser::cdp::LoginFormSelectors {
                                username_selector: "input[type=\"email\"], input[type=\"text\"], input[name*=\"user\"], input[name*=\"email\"]".to_string(),
                                password_selector: "input[type=\"password\"]".to_string(),
                                totp_selector: Some("input[autocomplete=\"one-time-code\"], input[name*=\"otp\"], input[name*=\"code\"]".to_string()),
                                submit_selector: Some("button[type=\"submit\"], input[type=\"submit\"]".to_string()),
                            };
                            orch.tool_vault_fill(
                                &sid_req,
                                &task_id_req,
                                cid_u64.map(|c| c as i64),
                                &meta.credential_id,
                                selectors,
                            )
                            .await
                        })
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        let zh = shell.active_lang_id().starts_with("zh");
                        match result {
                            Ok(Ok(_)) => {
                                shell.show_non_chat_toast(
                                    if zh {
                                        "已从本地零知识密码库安全填入凭据（请核对页面状态后点击继续执行）。"
                                    } else {
                                        "Credentials filled from local zero-knowledge vault."
                                    }
                                    .to_string(),
                                    3000,
                                    cx,
                                );
                            }
                            Ok(Err(BotBrowserError::ApprovalRequired { .. })) => {
                                shell.show_non_chat_toast(
                                    if zh {
                                        "请在安全确认卡中确认使用密码库凭据。"
                                    } else {
                                        "Please confirm credential reuse on the security card."
                                    }
                                    .to_string(),
                                    2800,
                                    cx,
                                );
                            }
                            Ok(Err(err)) => {
                                shell.show_non_chat_toast(
                                    if zh {
                                        format!("密码库填入未完成：{err}（请直接在右侧实时浏览器完成登录）")
                                    } else {
                                        format!("Vault fill skipped: {err}")
                                    },
                                    3200,
                                    cx,
                                );
                            }
                            Err(e) => {
                                shell.show_non_chat_toast(
                                    format!("Vault fill task error: {e}"),
                                    2800,
                                    cx,
                                );
                            }
                        }
                    });
                })
                .detach();
            }
            BotAssistCardAction::MiniAppReviewConsent {
                card_id,
                draft_id,
                approved,
            } => {
                self.handle_miniapp_review_card_consent(card_id, draft_id, approved, cx);
            }
            BotAssistCardAction::MiniAppReviewRetry { card_id, draft_id } => {
                self.handle_miniapp_review_card_retry(card_id, draft_id, cx);
            }
            BotAssistCardAction::MiniAppReviewAskBotFix { card_id, draft_id } => {
                self.handle_miniapp_review_card_ask_bot_fix(card_id, draft_id, cx);
            }
            BotAssistCardAction::MiniAppReviewOpenApp { app_id, slug } => {
                self.miniapp_studio_open_published_app(app_id, slug, cx);
            }
            BotAssistCardAction::MiniAppReviewOpenStore => {
                self.miniapp_studio_open_app_store(cx);
            }
            BotAssistCardAction::MiniAppReviewOpenSettings => {
                self.miniapp_studio_open_settings_providers(cx);
            }
            BotAssistCardAction::MiniAppReviewVerifyDomain {
                card_id,
                draft_id,
                challenge_id,
                method,
            } => {
                self.handle_miniapp_review_card_verify_domain(
                    card_id,
                    draft_id,
                    challenge_id,
                    method,
                    cx,
                );
            }
            BotAssistCardAction::MiniAppReviewCopyText { text, label } => {
                self.miniapp_studio_copy_text(text, label, cx);
            }
        }
    }

    /// Schedules a 525ms wakeup so armed 500ms `InputGuard`s unlock automatically on screen.
    fn schedule_domain_approval_guard_tick(&self, cx: &mut Context<Self>) {
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let (tx, rx) = futures::channel::oneshot::channel::<()>();
            tokio_handle.spawn(async move {
                tokio::time::sleep(Duration::from_millis(
                    bot_browser::engine::prompts::ACTIVATION_DELAY_MS + 25,
                ))
                .await;
                let _ = tx.send(());
            });
            let _ = rx.await;
            let _ = weak.update(app, |shell, cx| {
                let prev_unlocked = shell
                    .bot_fusion
                    .side_panel
                    .state
                    .browser
                    .pending_domain_approval
                    .as_ref()
                    .map(|b| b.armed_unlocked);
                let ticked = shell.stage.update(cx, |st, st_cx| {
                    let changed = st.tick_domain_approval_guards();
                    if changed {
                        st_cx.notify();
                    }
                    changed
                });
                shell.sync_side_browser_pane_from_workspace(cx);
                let new_unlocked = shell
                    .bot_fusion
                    .side_panel
                    .state
                    .browser
                    .pending_domain_approval
                    .as_ref()
                    .map(|b| b.armed_unlocked);
                if ticked || prev_unlocked != new_unlocked {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Synchronizes all UI surfaces after a domain approval is resolved (either from the chat
    /// timeline card or from the `BrowserWorkspace` top approval bar): removes pending state,
    /// updates the chat timeline card to `Completed`/`Denied`, persists card state, and
    /// idempotently persists `AllowAlways` rules.
    fn finalize_resolved_domain_approval_ui(
        &mut self,
        mut resolved_card: crate::views::stage::cards::BrowserDomainApprovalCard,
        decision: &fabushi_agent::hermes::browser_session::OriginApprovalDecision,
        sync_workspace_bar: bool,
        cx: &mut Context<Self>,
    ) {
        let approval_id = resolved_card.approval_id.clone();
        let card_id = resolved_card.card_id.clone();
        self.bot_browser
            .pending_domain_approvals
            .remove(&approval_id);
        if matches!(
            decision,
            fabushi_agent::hermes::browser_session::OriginApprovalDecision::AllowAlways
        ) {
            let canonical_rule =
                fabushi_agent::hermes::browser_session::canonical_allow_always_rule_for(
                    &resolved_card.origin,
                    &resolved_card.host,
                    resolved_card.is_loopback,
                );
            let _ = self.persist_allowed_browser_origin_rule(&canonical_rule, cx);
        }
        resolved_card.apply_decision(decision);
        let cid_u64 = self.resolve_bot_card_chat_id(&card_id, None, cx);
        self.stage.update(cx, |st, st_cx| {
            st.update_bot_assist_card_status(
                cid_u64,
                &card_id,
                resolved_card.status,
                resolved_card.status_note.clone(),
                None,
                None,
                None,
            );
            st_cx.notify();
        });
        self.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);
        if sync_workspace_bar {
            if let Some(ref bw) = self.browser_workspace {
                let aid = approval_id.clone();
                bw.update(cx, |w, wcx| {
                    w.clear_pending_domain_approval(Some(&aid), wcx);
                });
            }
            self.sync_side_browser_pane_from_workspace(cx);
            cx.notify();
        }
    }

    /// Cleans up UI cards, `BrowserWorkspace`, and side-panel banners when a domain approval
    /// resolves, times out, or is cancelled (e.g. turn aborted / future dropped).
    pub fn handle_browser_domain_approval_resolved(
        &mut self,
        approval_id: String,
        decision: fabushi_agent::hermes::browser_session::OriginApprovalDecision,
        timed_out: bool,
        cancelled: bool,
        cx: &mut Context<Self>,
    ) {
        let card_opt = self
            .bot_browser
            .pending_domain_approvals
            .remove(&approval_id)
            .or_else(|| {
                let cid_key = format!("browser_domain_approval_{approval_id}");
                self.stage
                    .read(cx)
                    .find_bot_assist_card(&cid_key)
                    .and_then(|m| match m.subagent_card.as_ref() {
                        Some(
                            crate::views::stage::cards::BotAssistCard::BrowserDomainApproval(c),
                        ) if matches!(
                            c.status,
                            AssistCardStatus::AwaitingUser | AssistCardStatus::TimedOutResumable
                        ) =>
                        {
                            Some(c.clone())
                        }
                        _ => None,
                    })
            });
        if let Some(mut card) = card_opt {
            if !timed_out && !cancelled {
                self.finalize_resolved_domain_approval_ui(card, &decision, true, cx);
                return;
            }
            let (status, note) = if timed_out {
                (
                    AssistCardStatus::Expired,
                    Some("域名白名单审批已超时，页面未加载".to_string()),
                )
            } else {
                (
                    AssistCardStatus::Cancelled,
                    Some("域名白名单审批已取消，页面未加载".to_string()),
                )
            };
            card.status = status;
            card.status_note = note.clone();
            let card_id = card.card_id.clone();
            let cid_u64 = self.resolve_bot_card_chat_id(&card_id, None, cx);
            self.stage.update(cx, |st, st_cx| {
                st.update_bot_assist_card_status(
                    cid_u64,
                    &card_id,
                    status,
                    note,
                    None,
                    None,
                    None,
                );
                st_cx.notify();
            });
            self.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);
        }
        if let Some(ref bw) = self.browser_workspace {
            let aid = approval_id;
            bw.update(cx, |w, wcx| {
                w.clear_pending_domain_approval(Some(&aid), wcx);
            });
        }
        self.sync_side_browser_pane_from_workspace(cx);
        cx.notify();
    }

    /// Marks all active `BrowserSubagentActivity` cards belonging to `chat_id` as `Completed`
    /// once the turn finishes (or terminates), synchronizing final sandbox downloads and updating
    /// both the chat timeline and the right-side browser summary banner.
    pub fn complete_browser_subagent_activity_cards_for_chat(
        &mut self,
        chat_id: u64,
        cx: &mut Context<Self>,
    ) {
        let matching_keys: Vec<String> = self
            .bot_browser
            .subagent_activity_cards
            .iter()
            .filter(|(_, card)| {
                card.status != bot_browser::AssistCardStatus::Completed
                    && self
                        .bot_browser
                        .card_locations
                        .get(&card.card_id)
                        .is_some_and(|&(cid, _)| cid == chat_id)
            })
            .map(|(k, _)| k.clone())
            .collect();
        if matching_keys.is_empty() {
            return;
        }
        let is_zh = self.active_lang_id().starts_with("zh");
        let ts = format_authoritative_timestamp(Some(chrono::Utc::now().timestamp_millis()));
        let mut last_summary: Option<String> = None;
        for key in matching_keys {
            let Some(entry) = self.bot_browser.subagent_activity_cards.get_mut(&key) else {
                continue;
            };
            if let Some(ref orch) = self.bot_browser.orchestrator {
                if let Some(sb) = orch.session_sandbox(&entry.browser_session_id) {
                    let dl = sb.downloads();
                    if !dl.is_empty() {
                        entry.sync_downloads(&dl);
                    }
                }
            }
            entry.mark_completed();
            let snapshot = entry.clone();
            let card_id = snapshot.card_id.clone();
            let owner_thread_id = self
                .bot_browser
                .card_threads
                .get(&card_id)
                .cloned()
                .flatten()
                .or_else(|| {
                    self.resolve_browser_session_thread_id(
                        chat_id,
                        &snapshot.browser_session_id,
                        None,
                        cx,
                    )
                });
            last_summary = Some(snapshot.summary_line(is_zh));
            let local_msg_id = self.bot_browser.allocate_local_msg_id(&card_id, chat_id);
            self.stage.update(cx, |st, st_cx| {
                st.upsert_subagent_card_in_thread(
                    chat_id,
                    owner_thread_id.as_deref(),
                    local_msg_id,
                    crate::views::stage::cards::BotAssistCard::BrowserSubagentActivity(snapshot),
                    ts.clone(),
                );
                st_cx.notify();
            });
            self.persist_bot_assist_card_by_id(Some(chat_id), &card_id, cx);
        }
        if let Some(summary) = last_summary {
            if let Some(ref bw) = self.browser_workspace {
                let s_clone = summary.clone();
                bw.update(cx, |w, wcx| {
                    w.set_subagent_step_summary(Some(s_clone), wcx);
                });
            }
            self.bot_fusion
                .side_panel
                .state
                .browser
                .subagent_step_summary = Some(summary);
        }
    }

    /// Handles a `HermesEvent::BrowserSubagentStep` event in Main Chat.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_browser_subagent_step_event(
        &mut self,
        chat_id: u64,
        subagent_session_id: String,
        browser_session_id: String,
        step_index: usize,
        operation: String,
        target: Option<String>,
        status: String,
        screenshot_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.handle_browser_subagent_step_event_in_thread(
            chat_id,
            None,
            subagent_session_id,
            browser_session_id,
            step_index,
            operation,
            target,
            status,
            screenshot_path,
            cx,
        );
    }

    /// Handles a `HermesEvent::BrowserSubagentStep` event inside `(chat_id, thread_id)`: updates
    /// the collapsible timeline activity card, syncs isolated sandbox downloads, and auto-slides
    /// the right-side live browser panel on first step when `auto_open_agent_pages == true`.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_browser_subagent_step_event_in_thread(
        &mut self,
        chat_id: u64,
        thread_id_opt: Option<String>,
        subagent_session_id: String,
        browser_session_id: String,
        step_index: usize,
        operation: String,
        target: Option<String>,
        status: String,
        screenshot_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let resolved_thread_id = self.resolve_browser_session_thread_id(
            chat_id,
            &browser_session_id,
            thread_id_opt.as_deref(),
            cx,
        );
        self.bot_browser
            .browser_session_threads
            .insert(browser_session_id.clone(), (chat_id, resolved_thread_id.clone()));
        let is_first_for_session = self
            .bot_browser
            .active_browser_subagent_sessions
            .insert(browser_session_id.clone());
        let mut allowed_screenshot_roots: Vec<PathBuf> = Vec::new();
        if let Some(ref orch) = self.bot_browser.orchestrator {
            if let Some(sb) = orch.session_sandbox(&browser_session_id) {
                allowed_screenshot_roots.push(sb.root_dir().to_path_buf());
            }
            allowed_screenshot_roots.push(orch.config().data_dir.clone());
        }
        let mut shot_png: Vec<u8> = Vec::new();
        if let Some(ref sp) = screenshot_path {
            if let Ok(bytes) = crate::views::stage::cards::read_verified_subagent_screenshot(
                Path::new(sp),
                &allowed_screenshot_roots,
            ) {
                shot_png = bytes;
            }
        }
        let sandbox_downloads = self
            .bot_browser
            .orchestrator
            .as_ref()
            .and_then(|o| o.session_sandbox(&browser_session_id))
            .map(|sb| sb.downloads())
            .unwrap_or_default();

        let entry = self
            .bot_browser
            .subagent_activity_cards
            .entry(subagent_session_id.clone())
            .or_insert_with(|| {
                crate::views::stage::cards::BrowserSubagentActivityCard::new(
                    subagent_session_id.clone(),
                    browser_session_id.clone(),
                )
            });
        entry.browser_session_id = browser_session_id.clone();
        entry.push_step(crate::views::stage::cards::BrowserSubagentStepItem {
            step_index,
            operation,
            target: target.clone(),
            status,
            screenshot_path,
        });
        if !shot_png.is_empty() {
            entry.latest_screenshot_png = shot_png;
        }
        if !sandbox_downloads.is_empty() {
            entry.sync_downloads(&sandbox_downloads);
        }
        let card_snapshot = entry.clone();
        let card_id = card_snapshot.card_id.clone();
        let summary_line = card_snapshot.summary_line(self.active_lang_id().starts_with("zh"));
        let local_msg_id = self.bot_browser.allocate_local_msg_id(&card_id, chat_id);
        self.bot_browser
            .card_threads
            .insert(card_id.clone(), resolved_thread_id.clone());
        let ts = format_authoritative_timestamp(Some(chrono::Utc::now().timestamp_millis()));
        self.stage.update(cx, |st, st_cx| {
            st.upsert_subagent_card_in_thread(
                chat_id,
                resolved_thread_id.as_deref(),
                local_msg_id,
                crate::views::stage::cards::BotAssistCard::BrowserSubagentActivity(card_snapshot),
                ts,
            );
            st_cx.notify();
        });
        self.persist_bot_assist_card_by_id(Some(chat_id), &card_id, cx);

        if let Some(ref bw) = self.browser_workspace {
            let sum_clone = summary_line.clone();
            bw.update(cx, |w, wcx| {
                w.set_subagent_step_summary(Some(sum_clone), wcx);
            });
        }
        self.bot_fusion
            .side_panel
            .state
            .browser
            .subagent_step_summary = Some(summary_line);

        if (is_first_for_session || step_index == 0)
            && self.preferences.browser.auto_open_agent_pages
            && self.active_panel == ActiveWorkspacePanel::Chats
        {
            // Never pre-navigate to `target` from step 0 before origin allowlist approval completes:
            // open the side panel onto a blank placeholder tab and let the agent's gated navigate
            // load the website only after approval succeeds.
            self.open_browser_live_preview_in_side_panel_with_options(
                Some(&browser_session_id),
                None,
                false,
                cx,
            );
        } else {
            self.sync_side_browser_pane_from_workspace(cx);
            cx.notify();
        }
    }

    /// Idempotent handler for both `HermesEvent::BrowserDomainApprovalRequired` and
    /// `BrowserAutomationEvent::DomainApprovalRequested`.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_browser_domain_approval_requested(
        &mut self,
        chat_id_opt: Option<u64>,
        approval_id: String,
        subagent_session_id: Option<String>,
        browser_session_id: String,
        origin: String,
        host: String,
        is_loopback: bool,
        display_warning: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.handle_browser_domain_approval_requested_in_thread(
            chat_id_opt,
            None,
            approval_id,
            subagent_session_id,
            browser_session_id,
            origin,
            host,
            is_loopback,
            display_warning,
            cx,
        );
    }

    /// Thread-aware handler for `HermesEvent::BrowserDomainApprovalRequired` and
    /// `BrowserAutomationEvent::DomainApprovalRequested`.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_browser_domain_approval_requested_in_thread(
        &mut self,
        chat_id_opt: Option<u64>,
        thread_id_opt: Option<String>,
        approval_id: String,
        subagent_session_id: Option<String>,
        browser_session_id: String,
        origin: String,
        host: String,
        is_loopback: bool,
        display_warning: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if subagent_session_id.is_some() {
            self.bot_browser
                .active_browser_subagent_sessions
                .insert(browser_session_id.clone());
        }
        let already_pending = self
            .bot_browser
            .pending_domain_approvals
            .contains_key(&approval_id);
        let card = crate::views::stage::cards::BrowserDomainApprovalCard::new(
            approval_id.clone(),
            subagent_session_id,
            browser_session_id.clone(),
            origin.clone(),
            host.clone(),
            is_loopback,
            display_warning.clone(),
        );
        self.bot_browser
            .pending_domain_approvals
            .insert(approval_id.clone(), card.clone());

        let resolved_chat_id = chat_id_opt
            .or_else(|| {
                self.bot_browser
                    .browser_registry
                    .tab_owner_chat_id(&browser_session_id)
                    .and_then(|c| (c > 0).then_some(c as u64))
            })
            .or_else(|| Self::extract_chat_id_from_browser_session_id(&browser_session_id))
            .or_else(|| self.bot_fusion.browser_tab_owner_chat(&browser_session_id))
            .or_else(|| {
                resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                )
            });
        if let Some(chat_id) = resolved_chat_id {
            let resolved_thread_id = self.resolve_browser_session_thread_id(
                chat_id,
                &browser_session_id,
                thread_id_opt.as_deref(),
                cx,
            );
            self.bot_browser.browser_session_threads.insert(
                browser_session_id.clone(),
                (chat_id, resolved_thread_id.clone()),
            );
            let card_id = card.card_id.clone();
            let local_msg_id = self.bot_browser.allocate_local_msg_id(&card_id, chat_id);
            self.bot_browser
                .card_threads
                .insert(card_id.clone(), resolved_thread_id.clone());
            let ts = format_authoritative_timestamp(Some(card.created_at_ms));
            self.stage.update(cx, |st, st_cx| {
                st.upsert_subagent_card_in_thread(
                    chat_id,
                    resolved_thread_id.as_deref(),
                    local_msg_id,
                    crate::views::stage::cards::BotAssistCard::BrowserDomainApproval(card.clone()),
                    ts,
                );
                st_cx.notify();
            });
            self.persist_bot_assist_card_by_id(Some(chat_id), &card_id, cx);
        }

        let bw = self.ensure_browser_workspace_background(cx);
        let card_for_bw = card.clone();
        bw.update(cx, |w, wcx| {
            w.set_pending_domain_approval(card_for_bw, wcx);
        });

        if !already_pending {
            // Schedule a 525ms wakeup so the 500ms InputGuard unlocks automatically on screen.
            self.schedule_domain_approval_guard_tick(cx);
        }

        if self.preferences.browser.auto_open_agent_pages
            && self.active_panel == ActiveWorkspacePanel::Chats
        {
            // Never pass the unapproved `origin` as a navigation URL: open the side panel
            // onto a blank/existing tab so the approval banner is shown before any page load.
            self.open_browser_live_preview_in_side_panel_with_options(
                Some(&browser_session_id),
                None,
                false,
                cx,
            );
        } else {
            self.sync_side_browser_pane_from_workspace(cx);
            cx.notify();
        }
    }


    /// Thread-aware handler for `HermesEvent::BrowserTakeoverRequired` (or converged legacy card).
    pub fn handle_browser_structured_takeover_requested_in_thread(
        &mut self,
        chat_id_opt: Option<u64>,
        thread_id_opt: Option<String>,
        subagent_session_id: Option<String>,
        browser_session_id: String,
        reason: bot_browser::TakeoverReason,
        cx: &mut Context<Self>,
    ) {
        if subagent_session_id.is_some() {
            self.bot_browser
                .active_browser_subagent_sessions
                .insert(browser_session_id.clone());
        }
        self.bot_browser
            .active_takeover_reasons
            .insert(browser_session_id.clone(), reason.clone());
        let is_zh = self.active_lang_id().starts_with("zh");
        let spec = crate::views::stage::cards::takeover_banner_spec(&reason, is_zh);
        let origin_str = reason.origin().to_string();

        let bw = self.ensure_browser_workspace_background(cx);
        let reason_bw = reason.clone();
        let sid_bw = browser_session_id.clone();
        bw.update(cx, |w, wcx| {
            w.set_tab_takeover_reason(&sid_bw, Some(reason_bw), wcx);
        });

        let resolved_chat_id = chat_id_opt
            .or_else(|| {
                self.bot_browser
                    .browser_registry
                    .tab_owner_chat_id(&browser_session_id)
                    .and_then(|c| (c > 0).then_some(c as u64))
            })
            .or_else(|| Self::extract_chat_id_from_browser_session_id(&browser_session_id))
            .or_else(|| self.bot_fusion.browser_tab_owner_chat(&browser_session_id))
            .or_else(|| {
                resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                )
            });
        if let Some(chat_id) = resolved_chat_id {
            let resolved_thread_id = self.resolve_browser_session_thread_id(
                chat_id,
                &browser_session_id,
                thread_id_opt.as_deref(),
                cx,
            );
            self.bot_browser.browser_session_threads.insert(
                browser_session_id.clone(),
                (chat_id, resolved_thread_id.clone()),
            );
            let card_id = self
                .stage
                .read(cx)
                .next_browser_live_card_id_for_session_in_thread(
                    chat_id,
                    resolved_thread_id.as_deref(),
                    &browser_session_id,
                );
            let existing_meta = self.stage.read(cx).find_bot_assist_card(&card_id).and_then(
                |c| match &c.payload {
                    AssistCardPayload::BrowserLivePreview {
                        target_url,
                        page_title,
                        png_bytes,
                        ..
                    } => Some((target_url.clone(), page_title.clone(), png_bytes.clone())),
                    _ => None,
                },
            );
            let (effective_url, effective_title, effective_png) = match existing_meta {
                Some((prev_url, prev_title, prev_png)) => {
                    let u = if !prev_url.trim().is_empty()
                        && !prev_url.trim().eq_ignore_ascii_case("about:blank")
                        && !prev_url.trim().eq_ignore_ascii_case("unknown")
                    {
                        prev_url
                    } else if !origin_str.trim().is_empty()
                        && !origin_str.trim().eq_ignore_ascii_case("unknown")
                    {
                        origin_str.clone()
                    } else {
                        String::new()
                    };
                    let t = if !prev_title.trim().is_empty() {
                        prev_title
                    } else {
                        spec.title.clone()
                    };
                    (u, t, prev_png)
                }
                None => {
                    let u = if !origin_str.trim().is_empty()
                        && !origin_str.trim().eq_ignore_ascii_case("unknown")
                    {
                        origin_str.clone()
                    } else {
                        String::new()
                    };
                    (u, spec.title.clone(), Vec::new())
                }
            };
            let now_ms = chrono::Utc::now().timestamp_millis();
            let payload = AssistCardPayload::BrowserLivePreview {
                card_id: card_id.clone(),
                task_id: browser_session_id.clone(),
                session_id: browser_session_id.clone(),
                chat_id: Some(chat_id as i64),
                origin: if !origin_str.trim().is_empty()
                    && !origin_str.trim().eq_ignore_ascii_case("unknown")
                {
                    origin_str.clone()
                } else {
                    Self::derive_browser_origin(&effective_url)
                },
                target_url: effective_url,
                page_title: effective_title,
                status_label: spec.badge_label.clone(),
                reason: Some(spec.guidance.clone()),
                png_bytes: effective_png,
                status: AssistCardStatus::AwaitingUser,
                status_note: None,
                created_at_ms: now_ms,
            };
            let local_msg_id = self.bot_browser.allocate_local_msg_id(&card_id, chat_id);
            self.bot_browser
                .card_threads
                .insert(card_id.clone(), resolved_thread_id.clone());
            let ts = format_authoritative_timestamp(Some(now_ms));
            self.stage.update(cx, |st, st_cx| {
                st.upsert_bot_assist_card_with_takeover_reason_in_thread(
                    chat_id,
                    resolved_thread_id.as_deref(),
                    local_msg_id,
                    payload,
                    Some(reason.clone()),
                    ts,
                );
                st_cx.notify();
            });
            self.persist_bot_assist_card_by_id(Some(chat_id), &card_id, cx);
        }

        if self.preferences.browser.auto_open_agent_pages
            && self.active_panel == ActiveWorkspacePanel::Chats
        {
            let url_opt = (!origin_str.trim().is_empty()
                && !origin_str.trim().eq_ignore_ascii_case("unknown"))
            .then_some(origin_str.as_str());
            self.open_browser_live_preview_in_side_panel(Some(&browser_session_id), url_opt, cx);
        } else {
            self.sync_side_browser_pane_from_workspace(cx);
            cx.notify();
        }
    }

    /// Unified handler for cancelling an active browser takeover from ANY UI surface
    /// (chat `BrowserTakeoverCard` or Side Panel Browser takeover prompt banner).
    pub fn cancel_browser_takeover_session(
        &mut self,
        explicit_card_id: Option<String>,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        let initial_sid = session_id.trim().to_string();
        let explicit_cid = explicit_card_id
            .as_deref()
            .and_then(|cid| self.resolve_bot_card_chat_id(cid, None, cx));
        let cid_u64 = explicit_cid
            .or_else(|| {
                self.bot_browser
                    .browser_registry
                    .tab_owner_chat_id(&initial_sid)
                    .and_then(|c| (c > 0).then_some(c as u64))
            })
            .or_else(|| Self::extract_chat_id_from_browser_session_id(&initial_sid))
            .or_else(|| self.bot_fusion.browser_tab_owner_chat(&initial_sid))
            .or_else(|| {
                resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                )
            });
        let target_thread_id = explicit_card_id
            .as_deref()
            .and_then(|card_id| {
                self.stage
                    .read(cx)
                    .find_bot_assist_card_message_with_thread(cid_u64, card_id)
                    .and_then(|(_, tid, _)| tid)
            })
            .or_else(|| {
                explicit_card_id
                    .as_deref()
                    .and_then(|card_id| self.bot_browser.card_threads.get(card_id).cloned().flatten())
            })
            .or_else(|| {
                cid_u64.and_then(|cid| {
                    self.resolve_browser_session_thread_id(cid, &initial_sid, None, cx)
                })
            });
        let resolved_card_id = explicit_card_id.or_else(|| {
            cid_u64.and_then(|cid| {
                self.stage
                    .read(cx)
                    .find_pending_browser_live_card_id_any_in_thread(
                        cid,
                        target_thread_id.as_deref(),
                        &initial_sid,
                    )
            })
        });
        let effective_sid = if !initial_sid.is_empty() {
            initial_sid
        } else {
            self.browser_workspace
                .as_ref()
                .map(|bw| bw.read(cx).active_session_id.clone())
                .unwrap_or_default()
        };
        if !effective_sid.is_empty() {
            self.bot_browser
                .active_takeover_reasons
                .remove(&effective_sid);
            if let Some(live_sess) = self
                .bot_browser
                .browser_registry
                .get_session(&effective_sid)
            {
                live_sess.user_cancel_ai();
            }
        }
        if let Some(ref bw) = self.browser_workspace {
            let sid = effective_sid.clone();
            bw.update(cx, |w, wcx| {
                w.set_tab_takeover_reason(&sid, None, wcx);
                if w.active_session_id == sid || sid.trim().is_empty() {
                    w.user_cancel_ai(wcx);
                } else {
                    w.clear_tab_user_control(&sid, wcx);
                }
            });
        }
        if let Some(cid) = cid_u64 {
            self.bot_browser
                .pending_takeover_resumes
                .remove(&(cid, target_thread_id));
        }
        if let Some(ref card_id) = resolved_card_id {
            self.stage.update(cx, |st, st_cx| {
                st.update_bot_assist_card_status(
                    cid_u64,
                    card_id,
                    AssistCardStatus::Cancelled,
                    None,
                    None,
                    None,
                    None,
                );
                st_cx.notify();
            });
            self.persist_bot_assist_card_by_id(cid_u64, card_id, cx);
        }
        self.sync_side_browser_pane_from_workspace(cx);
        cx.notify();
    }

    /// Builds the continuation prompt sent to wake a bot when the user clicks "我已完成" /
    /// "I'm done" / "继续执行" / "完成" after the original turn is no longer suspended on
    /// `BrowserControlGate` (e.g. `wait_for_finish: false`, app restart, QR expiry, or timeout).
    pub(crate) fn build_browser_takeover_resume_prompt(
        session_id: &str,
        live_url: Option<&str>,
        live_title: Option<&str>,
        takeover_reason: Option<&str>,
        is_zh: bool,
    ) -> String {
        let mut lines = Vec::new();
        if is_zh {
            lines.push(
                "[BROWSER_TAKEOVER_COMPLETED] 用户已在内置浏览器中完成手动操作并点击了「我已完成」。"
                    .to_string(),
            );
        } else {
            lines.push(
                "[BROWSER_TAKEOVER_COMPLETED] The user completed the manual browser step and clicked 'I'm done'."
                    .to_string(),
            );
        }
        if !session_id.trim().is_empty() {
            lines.push(format!("- browser session_id: {}", session_id.trim()));
        }
        if let Some(u) = live_url.map(str::trim).filter(|s| !s.is_empty()) {
            lines.push(format!("- current_url: {u}"));
        }
        if let Some(t) = live_title.map(str::trim).filter(|s| !s.is_empty()) {
            lines.push(format!("- page_title: {t}"));
        }
        if let Some(r) = takeover_reason.map(str::trim).filter(|s| !s.is_empty()) {
            lines.push(format!("- completed_step: {r}"));
        }
        if is_zh {
            lines.push(
                "请立即调用 browser_snapshot（使用上述 session_id）检查当前页面最新状态，并直接继续完成原定任务；不要重复要求已完成的操作，也不要停下来询问是否继续。"
                    .to_string(),
            );
        } else {
            lines.push(
                "Immediately call browser_snapshot (using the session_id above) to inspect the latest page state and continue executing the original task without re-asking for the completed step or stopping to ask whether to proceed."
                    .to_string(),
            );
        }
        lines.join("\n")
    }

    /// Unified handler for completing a browser takeover from ANY UI surface:
    /// - Chat `BrowserTakeoverCard` ("我已完成" / "I'm done")
    /// - Side Panel Browser takeover prompt box ("我已完成" / "I'm done") & header ("继续执行" / "Resume")
    /// - Full Browser View floating dock ("完成" / "Done") & takeover banner
    ///
    /// Guarantees the bot ALWAYS continues:
    /// 1. If a live agent tool call (`request_takeover_and_wait`, `prepare_step`, `human_assist_qr`)
    ///    is actively suspended on `BrowserControlGate`, wakes it in-place and immediately restores
    ///    working/thinking UI feedback (even if the user switched chats/tabs while waiting).
    /// 2. If NO live coroutine is suspended (e.g. `wait_for_finish = false`, long idle / QR expiry,
    ///    app restart with SQLite-hydrated card, or prior turn finished), binds any live CEF tab in
    ///    `BrowserWorkspace` back to `session_id` in `browser_registry` and automatically spawns (or
    ///    queues behind an in-flight turn) a continuation turn on the canonical conversation session
    ///    (preserving Main Chat vs Side Chat thread isolation).
    pub fn complete_browser_takeover_and_resume(
        &mut self,
        explicit_card_id: Option<String>,
        session_id: String,
        pre_resumed_waiter: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let initial_sid = session_id.trim().to_string();
        let explicit_cid = explicit_card_id
            .as_deref()
            .and_then(|cid| self.resolve_bot_card_chat_id(cid, None, cx));
        let cid_u64 = explicit_cid
            .or_else(|| {
                self.bot_browser
                    .browser_registry
                    .tab_owner_chat_id(&initial_sid)
                    .and_then(|c| (c > 0).then_some(c as u64))
            })
            .or_else(|| Self::extract_chat_id_from_browser_session_id(&initial_sid))
            .or_else(|| self.bot_fusion.browser_tab_owner_chat(&initial_sid))
            .or_else(|| {
                resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                )
            });

        let initial_thread_id = explicit_card_id
            .as_deref()
            .and_then(|card_id| {
                self.stage
                    .read(cx)
                    .find_bot_assist_card_message_with_thread(cid_u64, card_id)
                    .and_then(|(_, tid, _)| tid)
            })
            .or_else(|| {
                explicit_card_id
                    .as_deref()
                    .and_then(|card_id| self.bot_browser.card_threads.get(card_id).cloned().flatten())
            })
            .or_else(|| {
                cid_u64.and_then(|cid| {
                    self.resolve_browser_session_thread_id(cid, &initial_sid, None, cx)
                })
            });

        let resolved_card_id = explicit_card_id.clone().or_else(|| {
            cid_u64.and_then(|cid| {
                self.stage
                    .read(cx)
                    .find_pending_browser_live_card_id_any_in_thread(
                        cid,
                        initial_thread_id.as_deref(),
                        &initial_sid,
                    )
            })
        });

        let card_thread_id = resolved_card_id.as_deref().and_then(|card_id| {
            self.stage
                .read(cx)
                .find_bot_assist_card_message_with_thread(cid_u64, card_id)
                .and_then(|(_, tid, _)| tid)
                .or_else(|| self.bot_browser.card_threads.get(card_id).cloned().flatten())
        });

        let card_meta = resolved_card_id.as_deref().and_then(|cid| {
            self.stage
                .read(cx)
                .find_bot_assist_card(cid)
                .and_then(|c| match &c.payload {
                    AssistCardPayload::BrowserLivePreview {
                        session_id: c_sid,
                        target_url,
                        origin,
                        page_title,
                        reason,
                        status,
                        ..
                    } => Some((
                        c_sid.clone(),
                        target_url.clone(),
                        origin.clone(),
                        page_title.clone(),
                        reason.clone(),
                        matches!(
                            status,
                            AssistCardStatus::Completed
                                | AssistCardStatus::SavedAndLoggedIn
                                | AssistCardStatus::Cancelled
                                | AssistCardStatus::Denied
                                | AssistCardStatus::Expired
                        ),
                    )),
                    _ => None,
                })
        });

        let was_already_terminal =
            explicit_card_id.is_some() && card_meta.as_ref().is_some_and(|m| m.5);

        let effective_sid = if !initial_sid.is_empty() {
            initial_sid
        } else if let Some(ref meta) = card_meta {
            if !meta.0.trim().is_empty() {
                meta.0.trim().to_string()
            } else {
                self.browser_workspace
                    .as_ref()
                    .map(|bw| bw.read(cx).active_session_id.clone())
                    .unwrap_or_default()
            }
        } else {
            self.browser_workspace
                .as_ref()
                .map(|bw| bw.read(cx).active_session_id.clone())
                .or_else(|| self.bot_browser.browser_registry.active_session_id())
                .unwrap_or_default()
        };

        let final_cid = cid_u64
            .or_else(|| {
                self.bot_browser
                    .browser_registry
                    .tab_owner_chat_id(&effective_sid)
                    .and_then(|c| (c > 0).then_some(c as u64))
            })
            .or_else(|| Self::extract_chat_id_from_browser_session_id(&effective_sid));
        let target_thread_id = card_thread_id.or(initial_thread_id).or_else(|| {
            final_cid.and_then(|cid| {
                self.resolve_browser_session_thread_id(cid, &effective_sid, None, cx)
            })
        });

        if !effective_sid.is_empty() {
            self.bot_browser
                .active_takeover_reasons
                .remove(&effective_sid);
        }
        if let Some(ref bw) = self.browser_workspace {
            let sid_clear = effective_sid.clone();
            bw.update(cx, |w, wcx| {
                w.set_tab_takeover_reason(&sid_clear, None, wcx);
            });
        }

        // 1. Resume in-memory BrowserControlGate (if present) and record whether a live waiter woke.
        let mut woke_active_waiter = pre_resumed_waiter.unwrap_or(false);
        if pre_resumed_waiter.is_none() {
            if !effective_sid.is_empty() {
                if let Some(live_sess) = self
                    .bot_browser
                    .browser_registry
                    .get_session(&effective_sid)
                {
                    woke_active_waiter |= live_sess.user_resume_ai_checked();
                }
            }
            if let Some(ref bw) = self.browser_workspace {
                let sid_clone = effective_sid.clone();
                let bw_woke = bw.update(cx, |w, wcx| {
                    if w.active_session_id == sid_clone || sid_clone.trim().is_empty() {
                        w.user_resume_ai_checked(false, wcx)
                    } else {
                        w.clear_tab_user_control(&sid_clone, wcx);
                        false
                    }
                });
                woke_active_waiter |= bw_woke;
            }
        } else if let Some(ref bw) = self.browser_workspace {
            if !effective_sid.is_empty() {
                let sid_clone = effective_sid.clone();
                bw.update(cx, |w, wcx| {
                    w.clear_tab_user_control(&sid_clone, wcx);
                });
            }
        }

        // 2. Mark the takeover card Completed and persist to SQLite (Main Chat or Side Chat).
        if let Some(ref card_id) = resolved_card_id {
            self.stage.update(cx, |st, st_cx| {
                st.update_bot_assist_card_status(
                    final_cid,
                    card_id,
                    AssistCardStatus::Completed,
                    None,
                    None,
                    None,
                    None,
                );
                st_cx.notify();
            });
            self.persist_bot_assist_card_by_id(final_cid, card_id, cx);
        }
        self.sync_side_browser_pane_from_workspace(cx);

        if was_already_terminal {
            cx.notify();
            return;
        }

        let lang = self.active_lang_id().to_string();
        let is_zh = lang.starts_with("zh");
        let resuming_txt =
            tr_str(&lang, "已接管完成，正在继续…", "Resuming after takeover…").to_string();

        // 3. If a live suspended tool call WAS woken, immediately restore visible working/thinking
        //    state (in case switching chats/tabs had reset `stage.bot_activity_state` to `idle`).
        if woke_active_waiter {
            if let Some(cid) = final_cid.filter(|&c| c > 0) {
                if target_thread_id.is_none() {
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.set_typing(cid, Some(resuming_txt.clone()));
                        sb.set_bot_execution_state(cid, "working");
                        sb_cx.notify();
                    });
                }
                let viewing_target = self.stage.update(cx, |st, st_cx| {
                    if st.is_viewing_thread(cid, target_thread_id.as_deref()) {
                        st.set_bot_activity("thinking", Some(resuming_txt.clone()));
                        st.start_bot_activity_ticker(st_cx);
                        st_cx.notify();
                        true
                    } else {
                        false
                    }
                });
                if viewing_target {
                    self.composer.update(cx, |c, ccx| {
                        c.set_agent_busy(true);
                        ccx.notify();
                    });
                }
            }
            cx.notify();
            return;
        }

        // 4. NO live coroutine was suspended waiting on `BrowserControlGate`!
        //    Bind any live CEF tab in BrowserWorkspace back to `effective_sid` so the resumed
        //    bot inspects the exact logged-in page, then automatically wake the bot.
        let card_url_hint = card_meta
            .as_ref()
            .map(|m| m.1.as_str())
            .filter(|u| !u.trim().is_empty())
            .or_else(|| {
                card_meta
                    .as_ref()
                    .map(|m| m.2.as_str())
                    .filter(|o| !o.trim().is_empty())
            });
        let mut live_url: Option<String> = None;
        let mut live_title: Option<String> = None;

        if !effective_sid.is_empty() {
            let needs_binding = self
                .bot_browser
                .browser_registry
                .get_session(&effective_sid)
                .map(|sess| {
                    sess.backend()
                        .cef_surface_target()
                        .is_some_and(|(host, tid)| !host.is_tab_alive(tid))
                })
                .unwrap_or(true);
            if let Some(ref bw) = self.browser_workspace {
                let sid_bind = effective_sid.clone();
                let hint_owned = card_url_hint.map(ToString::to_string);
                if needs_binding {
                    let bound = bw.update(cx, |w, wcx| {
                        w.bind_live_cef_tab_for_session(
                            &sid_bind,
                            hint_owned.as_deref(),
                            false,
                            wcx,
                        )
                    });
                    if let Some((_, u, t)) = bound {
                        live_url = u;
                        live_title = t;
                    }
                }
                if live_url.is_none() || live_title.is_none() {
                    let (u, t) = bw
                        .read(cx)
                        .live_url_and_title_for_session(&sid_bind, hint_owned.as_deref());
                    if live_url.is_none() {
                        live_url = u;
                    }
                    if live_title.is_none() {
                        live_title = t;
                    }
                }
            }
            if self
                .bot_browser
                .browser_registry
                .get_session(&effective_sid)
                .is_some()
            {
                self.bot_browser
                    .browser_registry
                    .set_active_session_id(Some(effective_sid.clone()));
            }
        }

        let effective_url = live_url.or_else(|| card_url_hint.map(ToString::to_string));
        let effective_title = live_title.or_else(|| {
            card_meta
                .as_ref()
                .map(|m| m.3.trim().to_string())
                .filter(|t| !t.is_empty())
        });
        let takeover_reason = card_meta.as_ref().and_then(|m| m.4.as_deref());

        let Some(cid) = final_cid.filter(|&c| c > 0) else {
            cx.notify();
            return;
        };
        if !self.is_authenticated || self.session_sync.user_id.is_none() {
            cx.notify();
            return;
        }
        if !self.can_run_local_fabushi_turn(cx) {
            if self.bot_browser.local_fabushi.is_some() {
                let msg = tr_str(
                    &lang,
                    "当前本地 AI 模型未就绪，无法自动继续，请检查模型配置后重试",
                    "Local AI provider is not ready; check provider settings to continue",
                );
                if self.is_chat_visible_for_toast(cid, cx) {
                    self.show_chat_toast(cid, msg, 3200, cx);
                }
            }
            cx.notify();
            return;
        }

        let prompt = Self::build_browser_takeover_resume_prompt(
            &effective_sid,
            effective_url.as_deref(),
            effective_title.as_deref(),
            takeover_reason,
            is_zh,
        );
        let bot_id_hint = Self::extract_bot_id_from_browser_session_id(&effective_sid);

        if self.is_group_chat_by_id(cid, cx) {
            let group_prompt = if let Some(bot_uid) = bot_id_hint {
                self.miniapps
                    .fabushi_bots
                    .iter()
                    .find(|fb| fb.bot_user_id == bot_uid && !fb.username.trim().is_empty())
                    .map(|fb| format!("@{} {}", fb.username.trim().trim_start_matches('@'), prompt))
                    .unwrap_or(prompt)
            } else {
                prompt
            };
            self.dispatch_local_group_turn(cid, None, None, group_prompt, Vec::new(), cx);
            cx.notify();
            return;
        }

        let target = self.resolve_fabushi_bot_target(cid, cx).or_else(|| {
            let bot_uid = bot_id_hint.unwrap_or(OFFICIAL_DEFAULT_BOT_USER_ID);
            let display = self
                .miniapps
                .fabushi_bots
                .iter()
                .find(|fb| fb.bot_user_id == bot_uid)
                .map(|fb| {
                    if fb.display_name.trim().is_empty() {
                        fb.username.clone()
                    } else {
                        fb.display_name.clone()
                    }
                })
                .unwrap_or_else(|| {
                    let st = self.stage.read(cx);
                    if st.active_chat_id == Some(cid) && !st.chat_title.trim().is_empty() {
                        st.chat_title.trim().to_string()
                    } else {
                        "Fabushi".to_string()
                    }
                });
            Some(LocalFabushiBotTarget {
                bot_user_id: bot_uid,
                display_name: display,
                provision_spec: None,
            })
        });

        let Some(target) = target else {
            cx.notify();
            return;
        };

        // Always keep the canonical Hermes conversation session (`local_chat_{cid}_bot_{bot_uid}`
        // or `_thread_{tid}`) so full conversation history is preserved in Main Chat or Side Chat.
        let turn_key: LocalTurnKey = (cid, target_thread_id.clone());
        if self.has_running_local_turn_in_thread(cid, target_thread_id.as_deref()) {
            self.bot_browser.pending_takeover_resumes.insert(
                turn_key,
                PendingBrowserTakeoverResume {
                    target,
                    hermes_session_id: None,
                    prompt,
                },
            );
            if target_thread_id.is_none() {
                self.sidebar.update(cx, |sb, sb_cx| {
                    sb.set_typing(cid, Some(resuming_txt.clone()));
                    sb.set_bot_execution_state(cid, "working");
                    sb_cx.notify();
                });
            }
            self.stage.update(cx, |st, st_cx| {
                if st.is_viewing_thread(cid, target_thread_id.as_deref()) {
                    st.set_bot_activity("thinking", Some(resuming_txt));
                    st.start_bot_activity_ticker(st_cx);
                    st_cx.notify();
                }
            });
        } else {
            self.spawn_local_fabushi_turn_in_thread(
                cid,
                target_thread_id,
                target,
                None,
                prompt,
                cx,
            );
        }
        cx.notify();
    }

    /// Resolves the active chat/bot identity for `BrowserDock` and tab owner avatars.
    pub fn active_browser_dock_owner(&self, cx: &App) -> crate::views::browser::BrowserTabOwner {
        let st = self.stage.read(cx);
        let chat_id = st.active_chat_id.unwrap_or(0);
        let initials = st.chat_avatar_initials.clone();
        let fallback_name = if !st.chat_title.trim().is_empty() {
            st.chat_title.trim().to_string()
        } else {
            "Assistant".to_string()
        };
        if let Some(ref fab) = st.active_fabushi_bot {
            let (shape, hue, color_hex) =
                crate::views::stage::openbot_stage_chrome::normalize_fabushi_plush_spec(
                    &fab.avatar_shape,
                    &fab.avatar_color,
                );
            let name = if fab.display_name.trim().is_empty() {
                if fab.agent_id.trim().is_empty() {
                    fallback_name.clone()
                } else {
                    fab.agent_id.clone()
                }
            } else {
                fab.display_name.trim().to_string()
            };
            // Match `render_fabushi_plush_avatar_interactive` seed resolution 1:1.
            let avatar_seed = if !fab.agent_id.trim().is_empty() {
                fab.agent_id.clone()
            } else {
                format!("bot_{chat_id}_{name}")
            };
            return crate::views::browser::BrowserTabOwner {
                agent_id: fab.agent_id.clone(),
                name,
                avatar_seed,
                avatar_hue: hue.or(Some(fabushi_ui_specs::contracts::avatar::AvatarHue::Violet)),
                avatar_color: color_hex,
                avatar_shape: shape
                    .or(Some(fabushi_ui_specs::contracts::avatar::BloubShape::Galet)),
                avatar_url: st.chat_avatar_url.clone(),
                raw_avatar_shape: fab.avatar_shape.clone(),
                raw_avatar_color: fab.avatar_color.clone(),
                is_bot: true,
                chat_id,
                initials,
            };
        }
        let is_bot = st.is_bot_chat;
        let agent_id = if chat_id != 0 {
            format!("chat-{chat_id}")
        } else {
            "default-agent".to_string()
        };
        let avatar_seed = if is_bot {
            format!("bot_{chat_id}_{fallback_name}")
        } else {
            agent_id.clone()
        };
        crate::views::browser::BrowserTabOwner {
            agent_id,
            name: fallback_name,
            avatar_seed,
            avatar_hue: Some(fabushi_ui_specs::contracts::avatar::AvatarHue::Violet),
            avatar_color: None,
            avatar_shape: Some(fabushi_ui_specs::contracts::avatar::BloubShape::Galet),
            avatar_url: st.chat_avatar_url.clone(),
            raw_avatar_shape: String::new(),
            raw_avatar_color: String::new(),
            is_bot,
            chat_id,
            initials,
        }
    }

    /// Synchronizes active chat/bot state into `BrowserWorkspace`'s floating `BrowserDock`.
    pub fn sync_browser_dock_context(&mut self, cx: &mut Context<Self>) {
        let Some(bw) = self.browser_workspace.clone() else {
            return;
        };
        let is_zh = self.active_lang_id().starts_with("zh");
        let owner = self.active_browser_dock_owner(cx);
        let (working, activity_label, latest_reply) = {
            let st = self.stage.read(cx);
            let busy = !st.bot_activity_state.is_empty()
                && !st.bot_activity_state.eq_ignore_ascii_case("idle");
            let label = if busy {
                Some(
                    crate::views::browser::browser_action_label(&st.bot_activity_state, is_zh)
                        .to_string(),
                )
            } else {
                None
            };
            let reply = st.messages.iter().rev().find_map(|m| {
                if m.direction == MessageDirection::Incoming {
                    if let MessageContent::Text { ref text, .. } = m.content {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            let is_q = trimmed.ends_with('?') || trimmed.ends_with('？');
                            return Some((format!("msg-{}", m.id), trimmed.to_string(), is_q));
                        }
                    }
                }
                None
            });
            (busy, label, reply)
        };
        let queued: Vec<(String, String)> = self
            .bot_fusion
            .snapshot
            .queue_items
            .iter()
            .map(|q| (q.delivery_id.clone(), q.text.clone()))
            .collect();
        bw.update(cx, |w, wcx| {
            w.sync_dock_agent_context(owner, working, activity_label, latest_reply, queued, wcx);
        });
    }

    /// Mirrors live `BrowserWorkspace::session` tabs, status, and preview image into both
    /// `bot_fusion.side_panel.state.browser` and `ContextInspector::synced_browser` (`bot资料页`)
    /// so all surfaces share the single source of truth.
    pub fn sync_side_browser_pane_from_workspace(&mut self, cx: &mut Context<Self>) {
        let Some(bw) = self.browser_workspace.clone() else {
            return;
        };
        let resolved_from_bar = bw.update(cx, |w, _| w.drain_resolved_domain_approvals());
        for (card, decision) in resolved_from_bar {
            self.finalize_resolved_domain_approval_ui(card, &decision, false, cx);
        }
        let is_zh = self.active_lang_id().starts_with("zh");
        let detached_browser_ids = self.floating_tabs.detached_browser_tab_ids();
        let owned_browser_ids = self.bot_fusion.side_panel.browser_tab_ids.clone();
        let owned_active_browser_id = self.bot_fusion.side_panel.active_browser_tab_id.clone();
        let (
            tabs,
            active_id,
            url_input,
            inspector_snap,
            pending_apr_banner,
            active_takeover_reason,
            subagent_step_summary,
        ) = {
            let r = bw.read(cx);
            let pending_apr_banner = r.pending_domain_approval.as_ref().map(|apr| {
                // Fail-closed: missing InputGuard keeps top-bar buttons locked.
                let armed_unlocked = r
                    .pending_domain_approval_guard
                    .as_ref()
                    .map(|g| g.is_unlocked(std::time::Instant::now()))
                    .unwrap_or(false);
                crate::views::openbot::side_panel::SideBrowserDomainApprovalBanner {
                    approval_id: apr.approval_id.clone(),
                    origin: apr.origin.clone(),
                    host: apr.host.clone(),
                    is_loopback: apr.is_loopback,
                    display_warning: apr.display_warning.clone(),
                    armed_unlocked,
                }
            });
            let subagent_step_summary = r.subagent_step_summary.clone();
            let owned_entries: Vec<&crate::views::browser::BrowserTabEntry> = owned_browser_ids
                .iter()
                .filter(|id| !detached_browser_ids.contains(*id))
                .filter_map(|id| r.session.tab_by_id(id))
                .collect();
            let tabs: Vec<crate::views::openbot::side_panel::SideBrowserTab> = owned_entries
                .iter()
                .map(|t| crate::views::openbot::side_panel::SideBrowserTab {
                    id: t.id.clone(),
                    title: t.preview_title(is_zh),
                    url: t.url.clone(),
                    group_label: (t.profile_id != "default").then(|| t.profile_id.clone()),
                    loading: t.loading,
                })
                .collect();
            let active_tab = owned_active_browser_id
                .as_deref()
                .and_then(|aid| owned_entries.iter().copied().find(|t| t.id == aid))
                .or_else(|| owned_entries.first().copied());
            let resolved_active_id = active_tab.map(|t| t.id.clone());
            let ws_matches_owned = resolved_active_id.is_some()
                && r.session.active_tab_id == resolved_active_id;
            let ctrl = if ws_matches_owned {
                r.control_mode()
            } else if let Some(ref aid) = resolved_active_id {
                self.bot_browser
                    .browser_registry
                    .get_session(aid)
                    .map(|s| s.control_mode())
                    .unwrap_or(bot_browser::BrowserControlMode::Idle)
            } else {
                bot_browser::BrowserControlMode::Idle
            };
            let active_takeover_reason = resolved_active_id
                .as_deref()
                .and_then(|aid| {
                    self.bot_browser
                        .active_takeover_reasons
                        .get(aid)
                        .cloned()
                        .or_else(|| r.takeover_reason_for_tab(aid))
                })
                .or_else(|| ws_matches_owned.then(|| r.active_takeover_reason.clone()).flatten());
            let needs_takeover = matches!(
                ctrl,
                bot_browser::BrowserControlMode::WaitingForTakeover { .. }
            );
            let status_label = match &ctrl {
                bot_browser::BrowserControlMode::WaitingForTakeover { .. } => if is_zh {
                    "须采取行动"
                } else {
                    "Action needed"
                }
                .to_string(),
                bot_browser::BrowserControlMode::UserTakeover { .. } => {
                    if is_zh { "控制中" } else { "Controlling" }.to_string()
                }
                bot_browser::BrowserControlMode::AiControlling { .. } => {
                    if is_zh { "运行中" } else { "Running" }.to_string()
                }
                bot_browser::BrowserControlMode::Idle => {
                    if is_zh {
                        format!("已同步 · {} 页", owned_entries.len())
                    } else {
                        format!("Synced · {} tab(s)", owned_entries.len())
                    }
                }
            };
            let preview_image = active_tab
                .and_then(|t| t.preview.image.clone())
                .or_else(|| {
                    ws_matches_owned
                        .then(|| {
                            r.cef_surface()
                                .and_then(|s| s.read(cx).rendered_image().cloned())
                        })
                        .flatten()
                })
                .or_else(|| {
                    ws_matches_owned
                        .then(|| {
                            r.cdp_surface()
                                .and_then(|s| s.read(cx).rendered_image().cloned())
                        })
                        .flatten()
                });
            let active_url = if ws_matches_owned && !r.current_url.trim().is_empty() {
                r.current_url.clone()
            } else {
                active_tab.map(|t| t.url.clone()).unwrap_or_default()
            };
            let active_title = if ws_matches_owned && !r.page_title.trim().is_empty() {
                r.page_title.clone()
            } else {
                active_tab
                    .map(|t| t.preview_title(is_zh))
                    .unwrap_or_default()
            };
            let insp_tabs: Vec<crate::views::drawer::inspector_tabs::SyncedBrowserTabSummary> =
                owned_entries
                    .iter()
                    .map(
                        |t| crate::views::drawer::inspector_tabs::SyncedBrowserTabSummary {
                            id: t.id.clone(),
                            title: t.preview_title(is_zh),
                            url: t.url.clone(),
                            loading: t.loading,
                            user_control: t.user_control,
                        },
                    )
                    .collect();
            let snap = crate::views::drawer::inspector_tabs::SyncedBrowserProfileSnapshot {
                active_session_id: resolved_active_id.clone(),
                active_url: active_url.clone(),
                active_title,
                status_label,
                needs_takeover,
                tabs: insp_tabs,
                preview_image,
            };
            let synced_url_input = if ws_matches_owned {
                r.url_input.clone()
            } else {
                active_url
            };
            (
                tabs,
                resolved_active_id,
                synced_url_input,
                snap,
                pending_apr_banner,
                active_takeover_reason,
                subagent_step_summary,
            )
        };
        self.bot_fusion.side_panel.state.browser.tabs = tabs;
        self.bot_fusion.side_panel.state.browser.active_tab_id = active_id;
        self.bot_fusion.side_panel.state.browser.address_input = url_input;
        self.bot_fusion
            .side_panel
            .state
            .browser
            .pending_domain_approval = pending_apr_banner;
        self.bot_fusion
            .side_panel
            .state
            .browser
            .active_takeover_reason = active_takeover_reason;
        self.bot_fusion
            .side_panel
            .state
            .browser
            .subagent_step_summary = subagent_step_summary;
        self.inspector.update(cx, |insp, icx| {
            insp.sync_browser_snapshot(inspector_snap, icx);
        });
    }

    /// Ensures `self.browser_workspace` exists in the background (hidden & occluded) so the Chat
    /// Right `SidePanel` (`BrowserPreviewSidebar`) shares the exact same `OpenBotBrowserSession`.
    pub fn ensure_browser_workspace_background(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<BrowserWorkspace> {
        if self.bot_browser.listener_generation == 0 {
            self.bot_browser.listener_generation = 1;
            self.spawn_bot_browser_registry_listener(1, cx);
        }
        if let Some(existing) = self.browser_workspace.clone() {
            return existing;
        }
        let harness = self.ensure_fabushi_harness();
        let data_dir = harness.bot_browser_dir(self.session_sync.user_id);
        harness.record_runtime_component("browser_workspace", &data_dir);
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let shared_fabushi = Arc::clone(&self.bot_browser.shared_local_fabushi);
        let cef_host = self.ensure_cef_host();
        let fp_runtime = self.ensure_fingerprint_runtime(cx);
        let cached_ns_view = self.bot_browser.macos_host_ns_view;
        let cfg = BrowserWorkspaceConfig {
            data_dir,
            account_scope_slug: self.active_account_scope_slug(),
            client: Some(Arc::clone(&self.client)),
            session_registry: Arc::clone(&self.bot_browser.browser_registry),
            orchestrator: self.bot_browser.orchestrator.clone(),
            cef_host: Some(cef_host),
            local_fabushi: self.bot_browser.local_fabushi.clone(),
            unlocked_vault_key: self.bot_browser.unlocked_vault_key.clone(),
            tokio_handle: Some(self.client.runtime().handle().clone()),
            palette: pal,
            language_id: lang,
            preferred_engine: self.preferences.browser.preferred_engine.clone(),
        };
        let created = cx.new(|wcx| {
            let mut w = BrowserWorkspace::new(cfg, wcx);
            if let Some((mgr, bridges, pool)) = fp_runtime {
                w.set_fingerprint_runtime(mgr, bridges, pool);
            }
            w.set_host_ns_view_addr(cached_ns_view);
            w.set_shared_local_fabushi(shared_fabushi);
            w.set_workspace_visible(false, wcx);
            w.set_occluded(true, wcx);
            w
        });
        let mut last_active_input = created.read(cx).active_input.clone();
        let mut last_input_gen = created.read(cx).active_input_generation();
        cx.observe(&created, move |shell, bw, cx| {
            let (current_active_input, current_input_gen) = {
                let bw_read = bw.read(cx);
                (
                    bw_read.active_input.clone(),
                    bw_read.active_input_generation(),
                )
            };
            if current_input_gen != last_input_gen {
                let was_non_none = last_active_input != ActiveBrowserInput::None;
                last_active_input = current_active_input.clone();
                last_input_gen = current_input_gen;
                let preedit_matches_current = current_active_input != ActiveBrowserInput::None
                    && shell.bot_browser.ime_preedit_input_gen == Some(current_input_gen);
                if (was_non_none || current_active_input == ActiveBrowserInput::None)
                    && !preedit_matches_current
                {
                    shell.ime.clear_preedit();
                    shell.bot_browser.ime_preedit_input_gen = None;
                }
            }
        })
        .detach();
        cx.subscribe(&created, |shell, _, ev, cx| {
            shell.handle_browser_workspace_event(ev, cx);
        })
        .detach();
        self.browser_workspace = Some(created.clone());
        self.sync_native_browser_backend_factory(cx);
        self.sync_browser_dock_context(cx);
        self.sync_side_browser_pane_from_workspace(cx);
        created
    }

    /// Opens `BrowserFullView` directly onto `tab_id` (defaulting to the active side-panel browser
    /// tab if `tab_id` is `None`, or creating a default tab if empty), matching OpenBot's
    /// click-to-open transition from `BrowserPreviewSidebar` (`image_3.png` -> `image_2.png`).
    pub fn open_browser_full_view_for_tab(
        &mut self,
        tab_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Entity<BrowserWorkspace> {
        let effective_tid = tab_id
            .map(str::to_string)
            .or_else(|| self.bot_fusion.side_panel.active_browser_tab_id.clone());
        let bw = self.open_browser_workspace(cx);
        bw.update(cx, |w, wcx| {
            if let Some(ref tid) = effective_tid {
                w.activate_tab(tid, wcx);
            } else if w.session.tabs.is_empty() {
                let _ = w.open_new_tab(None, None, false, None, wcx);
            }
            w.session.mark_all_tabs_noticed();
        });
        self.sync_browser_dock_context(cx);
        self.sync_side_browser_pane_from_workspace(cx);
        bw
    }

    /// Returns cleanly from `BrowserFullView` (`image_2.png`) back to Chat (`image.png`),
    /// adopting the active fullscreen tab (and any unowned user tabs created in fullscreen)
    /// into the active chat's right `SidePanel` so returning to Chat never drops the active page
    /// or snaps back to a stale default tab.
    pub fn return_from_browser_to_chat(
        &mut self,
        open_browser_side_panel: bool,
        cx: &mut Context<Self>,
    ) {
        let (fs_active_tid, fs_live_tab_ids): (Option<String>, Vec<String>) = self
            .browser_workspace
            .as_ref()
            .map(|bw| {
                let r = bw.read(cx);
                let active = r.session.active_tab_id.clone();
                let ids = r.session.tabs.iter().map(|t| t.id.clone()).collect();
                (active, ids)
            })
            .unwrap_or_else(|| (None, Vec::new()));

        self.hide_browser_native_webview(cx);
        // Switch back to `Chats` FIRST so `activate_nav_destination` does not later hide/occlude
        // the side-panel browser surface opened below.
        self.activate_nav_destination(NavDestination::Chats, cx);

        let active_cid = self.ensure_active_side_panel_chat_bound(cx);
        for tid in &fs_live_tab_ids {
            if !self.is_browser_tab_owned_anywhere(tid) {
                let make_active = fs_active_tid.as_deref() == Some(tid.as_str());
                self.register_browser_tab_for_chat(active_cid, tid.clone(), make_active, false, cx);
            }
        }
        if let Some(ref active_tid) = fs_active_tid {
            if self
                .bot_fusion
                .side_panel
                .browser_tab_ids
                .iter()
                .any(|id| id == active_tid)
            {
                self.bot_fusion.side_panel.active_browser_tab_id = Some(active_tid.clone());
            }
        }
        if self.bot_fusion.side_panel.browser_tab_ids.len() > 1 {
            self.bot_fusion.side_panel.browser_page_tabs_shown = true;
        }

        if open_browser_side_panel {
            self.open_unified_side_panel_pane(
                crate::views::openbot::side_panel::SidePanelPaneKind::Browser,
                cx,
            );
            self.notify_browser_surface_view_transition(cx);
        }
        self.sync_side_browser_pane_from_workspace(cx);
        cx.notify();
    }

    /// Opens or focuses the built-in `BrowserWorkspace` panel and wires shared `BrowserSessionRegistry`.
    pub fn open_browser_workspace(&mut self, cx: &mut Context<Self>) -> Entity<BrowserWorkspace> {
        self.leave_community_panel_if_active(cx);
        self.cleanup_settings_panel_if_active(cx);
        let was_outside = self.active_panel != ActiveWorkspacePanel::Browser;
        if was_outside {
            self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        }
        self.active_panel = ActiveWorkspacePanel::Browser;
        self.sync_nav_rail_destination_silent(NavDestination::Browser, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        self.sidebar.update(cx, |sb, scx| {
            if sb.search_focused {
                sb.search_focused = false;
                scx.notify();
            }
        });
        self.composer.update(cx, |c, ccx| {
            if c.is_input_focused {
                c.is_input_focused = false;
                ccx.notify();
            }
        });

        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let shared_fabushi = Arc::clone(&self.bot_browser.shared_local_fabushi);
        let external_occluded = self.has_browser_visual_occlusion_overlay(cx);
        let bw = self.ensure_browser_workspace_background(cx);
        bw.update(cx, |w, wcx| {
            let was_hidden = was_outside || !w.is_workspace_visible() || w.is_externally_occluded();
            if was_hidden && w.active_input != ActiveBrowserInput::None {
                w.set_active_input(ActiveBrowserInput::None, None, wcx);
            }
            w.set_shared_local_fabushi(shared_fabushi);
            let side_occluded = w.is_side_panel_occluded();
            w.sync_visibility_state(true, external_occluded, side_occluded, false, wcx);
            if external_occluded {
                w.set_native_webview_hidden(true);
            }
            w.notify_surface_view_transition(wcx);
            if let Some(ref orch) = self.bot_browser.orchestrator {
                w.set_orchestrator(Arc::clone(orch));
            }
            if let Some(ref host) = self.bot_browser.local_fabushi {
                w.set_local_fabushi(Arc::clone(host));
            }
            w.set_unlocked_vault_key(self.bot_browser.unlocked_vault_key.clone());
            w.sync_theme_and_locale(pal, lang.clone(), wcx);
            w.session.mark_all_tabs_noticed();
        });
        self.sync_browser_dock_context(cx);
        self.sync_side_browser_pane_from_workspace(cx);
        cx.notify();
        bw
    }

    pub fn browser_workspace(&self) -> Option<&Entity<BrowserWorkspace>> {
        self.browser_workspace.as_ref()
    }

    pub fn hide_browser_native_webview(&mut self, cx: &mut Context<Self>) {
        let should_clear_ime = self.active_panel == ActiveWorkspacePanel::Browser
            || self.browser_workspace.as_ref().is_some_and(|bw| {
                let r = bw.read(cx);
                r.is_workspace_visible() || r.has_focused_text_input()
            });
        if should_clear_ime {
            self.ime.clear_preedit();
            self.bot_browser.ime_preedit_input_gen = None;
        }
        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                if w.active_input != ActiveBrowserInput::None {
                    w.set_active_input(ActiveBrowserInput::None, None, wcx);
                }
                w.set_workspace_visible(false, wcx);
                w.set_occluded(true, wcx);
            });
        }
    }

    /// Leaves `ActiveWorkspacePanel::Browser` cleanly, clearing IME preedit and hiding/occluding `BrowserWorkspace`.
    pub fn leave_browser_panel_if_active(&mut self, cx: &mut Context<Self>) {
        if self.active_panel == ActiveWorkspacePanel::Browser {
            self.hide_browser_native_webview(cx);
        }
    }

    /// Occludes `BrowserWorkspace` (and `CommunityWorkspace`) when a shell modal/drawer/overlay opens on top of it.
    pub fn occlude_browser_for_overlay(&mut self, cx: &mut Context<Self>) {
        if self.active_panel == ActiveWorkspacePanel::Browser {
            self.ime.clear_preedit();
            self.bot_browser.ime_preedit_input_gen = None;
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    if w.active_input != ActiveBrowserInput::None {
                        w.set_active_input(ActiveBrowserInput::None, None, wcx);
                    }
                    w.set_occluded(true, wcx);
                });
            }
        }
        self.occlude_community_for_overlay(cx);
    }

    /// Toggles the sidebar Account Popover cleanly while preventing occluded Browser/Community input/IME leaks.
    pub fn toggle_account_popover(&mut self, cx: &mut Context<Self>) {
        let opening = !self.sidebar.read(cx).is_account_popover_open;
        self.ime.clear_preedit();
        self.bot_browser.ime_preedit_input_gen = None;
        self.community_ime_preedit_input_gen = None;
        if opening {
            self.occlude_browser_for_overlay(cx);
            self.occlude_community_for_overlay(cx);
        }
        self.sidebar.update(cx, |s, s_cx| {
            s.is_account_popover_open = opening;
            s.cancel_compose_mode();
            s_cx.notify();
        });
        if !opening && self.active_panel == ActiveWorkspacePanel::Browser {
            let occluded = self.has_browser_visual_occlusion_overlay(cx);
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    w.set_occluded(occluded, wcx);
                });
            }
        }
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        } else {
            self.sync_compose_state_to_composer(true, cx);
        }
        cx.notify();
    }



    pub fn browser_navigate(&mut self, url: &str, cx: &mut Context<Self>) {
        let bw = self.open_browser_workspace(cx);
        bw.update(cx, |w, wcx| {
            w.navigate(url, wcx);
        });
    }









    /// Returns (or initializes) the shared-binary, per-account-profile `CefEngineHost`.
    /// The ~150-300 MB CEF 156 engine binary lives once under `<app_root_dir>/global/browser-engine`
    /// while cookies, history, zoom, and site permissions remain strictly isolated per account.
    pub fn ensure_cef_host(&mut self) -> Arc<bot_browser::engine::CefEngineHost> {
        let harness = self.ensure_fabushi_harness();
        let data_dir = harness.bot_browser_dir(self.session_sync.user_id);
        let expected_cef_dir = data_dir.join("cef_engine");
        let shared_engine_root = harness.shared_browser_engine_root();
        harness.record_runtime_component("cef_engine", &shared_engine_root);

        let needs_rebind = self
            .bot_browser
            .cef_host
            .as_ref()
            .is_some_and(|existing| existing.data_dir() != expected_cef_dir);
        if needs_rebind {
            if let Some(old) = self.bot_browser.cef_host.take() {
                eprintln!(
                    "[cef-host] rebinding CefEngineHost from {} to {} (user_id={:?})",
                    old.data_dir().display(),
                    expected_cef_dir.display(),
                    self.session_sync.user_id,
                );
                old.shutdown();
            }
        }

        let host = self
            .bot_browser
            .cef_host
            .get_or_insert_with(|| {
                let h = bot_browser::engine::CefEngineHost::new_with_engine_root(
                    expected_cef_dir,
                    shared_engine_root,
                );
                #[cfg(target_os = "macos")]
                h.set_host_passkeys(
                    crate::platform::mac::webauthn_mac::has_macos_web_browser_passkey_entitlement(),
                );
                h.set_host_file_dialogs(
                    !crate::views::browser::BrowserWorkspace::is_headless_or_offline_env(),
                );
                h
            })
            .clone();
        host.set_profile_store_base_dir(Some(data_dir));
        host.set_tokio_handle(self.client.runtime().handle().clone());
        host.set_locale(self.active_lang_id());
        host.set_search_engine(bot_browser::engine::SearchEngine::from_id(
            &self.preferences.browser.default_search_engine,
        ));
        host.set_share_sign_ins(self.preferences.browser.share_signins_with_remote);
        host.set_color_scheme(self.theme_state.palette.openbot_palette().scheme.is_dark());

        let explicit_wk = matches!(
            self.preferences
                .browser
                .preferred_engine
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "wkwebview" | "webkit" | "safari"
        );
        if !explicit_wk
            && self.preferences.browser.background_prefetch_engine
            && !BrowserWorkspace::is_headless_or_offline_env()
        {
            let handle = self.client.runtime().handle().clone();
            host.prefetch_in_background(&handle);
        }
        self.sync_desktop_ipc_browser_rpc();
        host
    }

    fn normalize_url_for_tab_reuse(url: &str) -> String {
        let trimmed = url.trim();
        if let Some((scheme, rest)) = trimmed.split_once("://") {
            let (host_port, tail) = match rest.find(['/', '?', '#']) {
                Some(idx) => (&rest[..idx], &rest[idx..]),
                None => (rest, ""),
            };
            let clean_tail = if tail == "/" { "" } else { tail };
            format!(
                "{}://{}{}",
                scheme.to_ascii_lowercase(),
                host_port.to_ascii_lowercase(),
                clean_tail
            )
        } else {
            trimmed.trim_end_matches('/').to_string()
        }
    }

    /// Opens an HTTP/HTTPS URL inside Fabushi's built-in browser:
    /// - When invoked from `Chats` (e.g., clicking a link inside a Bot reply), opens or reuses a
    ///   tab directly inside the active chat/bot's right `SidePanel` Browser and registers it in
    ///   `side_panel.browser_tab_ids` so it stays visible in split view, full view, and never gets
    ///   orphaned in standalone browser limbo.
    /// - When invoked outside `Chats` (e.g., already in `ActiveWorkspacePanel::Browser`), opens
    ///   or reuses the tab in `BrowserWorkspace` and claims it for the active chat.
    pub fn open_url_in_builtin_browser(&mut self, url: &str, cx: &mut Context<Self>) {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return;
        }
        let target_norm = Self::normalize_url_for_tab_reuse(trimmed);

        if self.active_panel == ActiveWorkspacePanel::Chats {
            let active_cid = self.ensure_active_side_panel_chat_bound(cx);
            let bw = self.ensure_browser_workspace_background(cx);
            let owned_ids = self.bot_fusion.side_panel.browser_tab_ids.clone();

            // 1. Reuse an existing live tab already owned by this chat with the same URL.
            let matching_owned_tid: Option<String> = {
                let r = bw.read(cx);
                owned_ids.iter().find_map(|tid| {
                    r.session.tab_by_id(tid).and_then(|t| {
                        (Self::normalize_url_for_tab_reuse(&t.url) == target_norm)
                            .then(|| tid.clone())
                    })
                })
            };

            // 2. Otherwise adopt an unowned live tab that already loaded this exact URL
            // (e.g., opened earlier by the bot's own browser tool) instead of spawning duplicates.
            let matching_unowned_tid: Option<String> = if matching_owned_tid.is_none() {
                let candidate_ids: Vec<String> = {
                    let r = bw.read(cx);
                    r.session
                        .tabs
                        .iter()
                        .filter(|t| Self::normalize_url_for_tab_reuse(&t.url) == target_norm)
                        .map(|t| t.id.clone())
                        .collect()
                };
                candidate_ids
                    .into_iter()
                    .find(|tid| !self.is_browser_tab_owned_anywhere(tid))
            } else {
                None
            };

            let target_tid = if let Some(tid) = matching_owned_tid {
                self.bot_fusion.side_panel.active_browser_tab_id = Some(tid.clone());
                Some(tid)
            } else if let Some(tid) = matching_unowned_tid {
                self.register_browser_tab_for_chat(active_cid, tid.clone(), true, false, cx);
                Some(tid)
            } else {
                let created_tid = bw.update(cx, |w, wcx| {
                    match w.open_new_tab(Some(trimmed), None, false, None, wcx) {
                        Ok(tid) => Some(tid),
                        Err(_) => {
                            w.navigate(trimmed, wcx);
                            w.session.active_tab_id.clone()
                        }
                    }
                });
                if let Some(ref tid) = created_tid {
                    self.register_browser_tab_for_chat(active_cid, tid.clone(), true, false, cx);
                }
                created_tid
            };

            if self.bot_fusion.side_panel.browser_tab_ids.len() > 1 {
                self.bot_fusion.side_panel.browser_page_tabs_shown = true;
            }
            if self.bot_fusion.side_panel.state.maximized
                && self.bot_fusion.side_panel.full_view_bot_dock_mode
                    == crate::views::app_shell::shell_bot_fusion::FullViewBotDockMode::ExpandedChat
            {
                self.set_full_view_bot_dock_mode(
                    crate::views::app_shell::shell_bot_fusion::FullViewBotDockMode::MinimizedIcon,
                    cx,
                );
            }
            if let Some(ref tid) = target_tid {
                bw.update(cx, |w, wcx| {
                    w.activate_tab(tid, wcx);
                    w.session.mark_all_tabs_noticed();
                });
            }
            self.open_unified_side_panel_pane(
                crate::views::openbot::side_panel::SidePanelPaneKind::Browser,
                cx,
            );
            self.sync_browser_dock_context(cx);
            self.sync_side_browser_pane_from_workspace(cx);
            cx.notify();
            return;
        }

        let bw = self.open_browser_workspace(cx);
        let existing_tid = {
            let r = bw.read(cx);
            r.session
                .tabs
                .iter()
                .find(|t| Self::normalize_url_for_tab_reuse(&t.url) == target_norm)
                .map(|t| t.id.clone())
        };
        let active_tid = bw.update(cx, |w, wcx| {
            let tid = if let Some(tid) = existing_tid {
                w.activate_tab(&tid, wcx);
                Some(tid)
            } else {
                match w.open_new_tab(Some(trimmed), None, false, None, wcx) {
                    Ok(tid) => Some(tid),
                    Err(_) => {
                        w.navigate(trimmed, wcx);
                        w.session.active_tab_id.clone()
                    }
                }
            };
            w.session.mark_all_tabs_noticed();
            tid
        });
        if let Some(tid) = active_tid {
            if !self.is_browser_tab_owned_anywhere(&tid) {
                let active_cid = self.ensure_active_side_panel_chat_bound(cx);
                self.register_browser_tab_for_chat(active_cid, tid, true, false, cx);
            }
        }
        self.sync_browser_dock_context(cx);
        self.sync_side_browser_pane_from_workspace(cx);
        cx.notify();
    }

    /// Returns (or lazily opens) the single canonical per-account fingerprint browser runtime
    /// (`FingerprintProfileManager`, `ProxyBridgeManager`, `CefEngineHostPool`), rooted at
    /// `bot_browser_dir(user_id)` and sharing `shared_browser_engine_root()`.
    ///
    /// Synchronizes the runtime onto `BrowserSessionRegistry` and `BotBrowserOrchestrator` so
    /// desktop UI, Settings, and AI bot tools always share the exact same profile DB and CEF host pool.
    pub fn ensure_fingerprint_runtime(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(
        Arc<bot_browser::FingerprintProfileManager>,
        Arc<bot_browser::ProxyBridgeManager>,
        Arc<bot_browser::CefEngineHostPool>,
    )> {
        let harness = self.ensure_fabushi_harness();
        let data_dir = harness.bot_browser_dir(self.session_sync.user_id);
        let shared_engine_root = harness.shared_browser_engine_root();

        let pool_matches = self.bot_browser.cef_host_pool.as_ref().is_some_and(|p| {
            p.data_dir() == data_dir.as_path() && p.engine_root() == shared_engine_root.as_path()
        });
        if !pool_matches {
            if let Some(old_pool) = self.bot_browser.cef_host_pool.take() {
                old_pool.shutdown_all();
            }
            self.bot_browser.proxy_bridge_manager.stop_all();
            self.bot_browser.fingerprint_profile_manager = None;
            self.bot_browser.fingerprint_open_inflight = false;
            self.bot_browser.fingerprint_open_generation =
                self.bot_browser.fingerprint_open_generation.wrapping_add(1);
        }

        let pool = if let Some(ref existing) = self.bot_browser.cef_host_pool {
            Arc::clone(existing)
        } else {
            let created = Arc::new(bot_browser::CefEngineHostPool::new(
                &data_dir,
                &shared_engine_root,
            ));
            #[cfg(target_os = "macos")]
            created.set_host_passkeys(
                crate::platform::mac::webauthn_mac::has_macos_web_browser_passkey_entitlement(),
            );
            created.set_host_file_dialogs(
                !crate::views::browser::BrowserWorkspace::is_headless_or_offline_env(),
            );
            self.bot_browser.cef_host_pool = Some(Arc::clone(&created));
            created
        };
        let bridges = Arc::clone(&self.bot_browser.proxy_bridge_manager);

        let mgr = if let Some(ref existing) = self.bot_browser.fingerprint_profile_manager {
            Arc::clone(existing)
        } else {
            self.start_fingerprint_runtime_open(data_dir, cx);
            return None;
        };
        self.bot_browser
            .browser_registry
            .set_fingerprint_profile_manager(Arc::clone(&mgr));
        if let Some(ref orch) = self.bot_browser.orchestrator {
            orch.attach_fingerprint_runtime(
                Arc::clone(&mgr),
                Arc::clone(&bridges),
                Arc::clone(&pool),
            );
        }
        Some((mgr, bridges, pool))
    }

    /// Opens the fingerprint vault on a background thread. The UI thread never waits on
    /// keychain, disk, or SQLite for this runtime. Failure stays closed: the manager is
    /// left unset and callers keep returning `None`.
    fn start_fingerprint_runtime_open(&mut self, data_dir: std::path::PathBuf, cx: &mut Context<Self>) {
        if self.bot_browser.fingerprint_open_inflight {
            return;
        }
        self.bot_browser.fingerprint_open_inflight = true;
        self.bot_browser.fingerprint_open_generation =
            self.bot_browser.fingerprint_open_generation.wrapping_add(1);
        let open_gen = self.bot_browser.fingerprint_open_generation;
        let expected_dir = data_dir.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let opened = app
                .background_executor()
                .spawn(async move {
                    bot_browser::FingerprintProfileManager::open_default(&data_dir)
                        .ok()
                        .map(Arc::new)
                })
                .await;
            let _ = weak.update(app, |shell, cx| {
                if shell.bot_browser.fingerprint_open_generation != open_gen {
                    return;
                }
                shell.bot_browser.fingerprint_open_inflight = false;
                let current_dir = shell
                    .ensure_fabushi_harness()
                    .bot_browser_dir(shell.session_sync.user_id);
                if current_dir != expected_dir {
                    return;
                }
                let Some(mgr) = opened else {
                    return;
                };
                shell.bot_browser.fingerprint_profile_manager = Some(Arc::clone(&mgr));
                let _ = shell.ensure_fingerprint_runtime(cx);
                let browser_workspace = shell.browser_workspace.clone();
                if let Some(bw) = browser_workspace {
                    if let Some((mgr, bridges, pool)) = shell.ensure_fingerprint_runtime(cx) {
                        bw.update(cx, |w, _| {
                            w.set_fingerprint_runtime(mgr, bridges, pool);
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Returns (or lazily opens) the persistent per-account `FingerprintProfileManager`.
    pub fn ensure_fingerprint_profile_manager(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Arc<bot_browser::FingerprintProfileManager>> {
        self.ensure_fingerprint_runtime(cx).map(|(mgr, _, _)| mgr)
    }

    /// Projects current CEF diagnostics, detected browsers, site permissions, and notices into `SettingsRouter`.
    pub fn sync_browser_settings_view(&mut self, cx: &mut Context<Self>) {
        let host = self.ensure_cef_host();
        let diagnostics = host.engine_diagnostics();
        let site_permissions = host.list_all_site_permissions();
        if !host.is_connected() {
            self.bot_browser.browser_cookie_count = None;
        }
        let fingerprint_profiles: Vec<crate::views::browser::FingerprintProfileUiItem> = self
            .ensure_fingerprint_profile_manager(cx)
            .and_then(|mgr| {
                if (90..=300).contains(&diagnostics.chromium_major) {
                    mgr.set_runtime_chromium_major(diagnostics.chromium_major);
                }
                mgr.list_profiles().ok()
            })
            .unwrap_or_default()
            .iter()
            .map(|rec| crate::views::browser::FingerprintProfileUiItem::from_record(rec, None, 0))
            .collect();
        let mut available_models: Vec<String> = Vec::new();
        for item in &self.magpie_local.discovered_items {
            if let Some(ref def_m) = item.account.default_model {
                let m = def_m.trim();
                if !m.is_empty() && !available_models.iter().any(|x| x == m) {
                    available_models.push(m.to_string());
                }
            }
            for m_raw in &item.available_models {
                let m = m_raw.trim();
                if !m.is_empty() && !available_models.iter().any(|x| x == m) {
                    available_models.push(m.to_string());
                }
            }
        }
        let snap = crate::views::settings::sections::BrowserSettingsSnapshot {
            diagnostics: Some(diagnostics),
            detected_browsers: self.bot_browser.browser_detected_sources.clone(),
            site_permissions,
            cookie_count: self.bot_browser.browser_cookie_count,
            status_notice: self.bot_browser.browser_settings_notice.clone(),
            busy_label: self.bot_browser.browser_settings_busy.clone(),
            available_models,
            extension: self.build_desktop_extension_snapshot(),
            sync_status: self.build_browser_sync_status_snapshot(cx),
            fingerprint_profiles,
            default_fingerprint_profile_id: self.bot_browser.default_fingerprint_profile_id.clone(),
            keepalive_sites: self.bot_browser.keepalive_sites.clone(),
            keepalive_busy: self.bot_browser.keepalive_in_flight,
        };
        self.settings_router.update(cx, |router, rcx| {
            router.sync_browser_snapshot(snap, rcx);
        });
    }

    /// Refreshes disk install status, local external browser discovery, and live cookie counts off-thread.
    pub fn refresh_browser_settings_async(&mut self, cx: &mut Context<Self>) {
        self.ensure_extension_bridge_started(cx);
        self.refresh_extension_sign_in_requests_async(cx);
        self.refresh_keepalive_sites_snapshot(cx);
        let host = self.ensure_cef_host();
        let status = host.refresh_installed_status();
        self.sync_browser_settings_view(cx);
        if matches!(
            status,
            bot_browser::engine::EngineStatus::Downloading { .. }
                | bot_browser::engine::EngineStatus::Verifying
                | bot_browser::engine::EngineStatus::Connecting
        ) {
            self.start_browser_status_poller(cx);
        }

        let tokio_handle = self.client.runtime().handle().clone();
        let host_bg = Arc::clone(&host);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let (tx, rx) = futures::channel::oneshot::channel();
            tokio_handle.spawn(async move {
                let detected =
                    tokio::task::spawn_blocking(bot_browser::engine::discover_external_browsers)
                        .await
                        .unwrap_or_default();
                let cookie_count = if host_bg.is_connected() {
                    host_bg.cookie_count_async().await.ok()
                } else {
                    None
                };
                let _ = tx.send((detected, cookie_count));
            });
            if let Ok((detected, cookie_count)) = rx.await {
                let _ = weak.update(app, |shell, cx| {
                    shell.bot_browser.browser_detected_sources = detected;
                    shell.bot_browser.browser_cookie_count = cookie_count;
                    shell.sync_browser_settings_view(cx);
                });
            }
        })
        .detach();
    }

    fn start_browser_status_poller(&mut self, cx: &mut Context<Self>) {
        self.bot_browser.browser_poll_generation =
            self.bot_browser.browser_poll_generation.wrapping_add(1);
        let poll_gen = self.bot_browser.browser_poll_generation;
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut idle_ticks = 0u8;
            loop {
                let (tx, rx) = futures::channel::oneshot::channel::<()>();
                tokio_handle.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let _ = tx.send(());
                });
                let _ = rx.await;
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.bot_browser.browser_poll_generation != poll_gen {
                            return false;
                        }
                        shell.sync_browser_settings_view(cx);
                        let st = shell
                            .bot_browser
                            .cef_host
                            .as_ref()
                            .map(|h| h.status())
                            .unwrap_or(bot_browser::engine::EngineStatus::NotInstalled);
                        let active = matches!(
                            st,
                            bot_browser::engine::EngineStatus::Downloading { .. }
                                | bot_browser::engine::EngineStatus::Verifying
                                | bot_browser::engine::EngineStatus::Connecting
                        );
                        if active {
                            idle_ticks = 0;
                            true
                        } else {
                            idle_ticks = idle_ticks.saturating_add(1);
                            if idle_ticks == 1
                                && matches!(st, bot_browser::engine::EngineStatus::Ready)
                            {
                                shell.sync_native_browser_backend_factory(cx);
                                if !shell.effective_prefers_native_wkwebview() {
                                    if let Some(ref bw) = shell.browser_workspace {
                                        let needs_switch = bw.read(cx).active_engine
                                            != crate::views::browser::BrowserEngineKind::CefEngine;
                                        if needs_switch {
                                            bw.update(cx, |w, wcx| {
                                                w.set_engine_kind(
                                                    crate::views::browser::BrowserEngineKind::CefEngine,
                                                    wcx,
                                                );
                                            });
                                        }
                                    }
                                }
                                shell.refresh_browser_settings_async(cx);
                            }
                            idle_ticks < 2
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Handles all typed events from `Settings > Browser`.
    pub fn handle_browser_settings_event(
        &mut self,
        ev: &crate::views::settings::sections::SettingsBrowserEvent,
        cx: &mut Context<Self>,
    ) {
        use crate::views::settings::sections::SettingsBrowserEvent;

        let is_zh = self.active_lang_id().starts_with("zh");
        match ev {
            SettingsBrowserEvent::UpdatePrefs(prefs) => {
                let prev_use_wk = self.effective_prefers_native_wkwebview();
                let prev_sync = self.preferences.browser.sync.clone();
                let prev_keepalive = self.preferences.browser.session_keepalive.clone();
                let next = prefs.clone();
                self.update_preferences(cx, |p| {
                    p.browser = next.clone();
                });
                let host = self.ensure_cef_host();
                host.set_search_engine(bot_browser::engine::SearchEngine::from_id(
                    &next.default_search_engine,
                ));
                host.set_share_sign_ins(next.share_signins_with_remote);
                let next_use_wk = self.effective_prefers_native_wkwebview();
                if prev_use_wk != next_use_wk {
                    self.sync_native_browser_backend_factory(cx);
                    if let Some(ref bw) = self.browser_workspace {
                        if next_use_wk {
                            bw.update(cx, |w, wcx| {
                                w.switch_to_native_wkwebview_with_cookies(None, wcx);
                            });
                        } else {
                            bw.update(cx, |w, wcx| {
                                w.set_engine_kind(
                                    crate::views::browser::BrowserEngineKind::CefEngine,
                                    wcx,
                                );
                            });
                        }
                    }
                    self.sync_side_browser_pane_from_workspace(cx);
                }
                self.sync_browser_subagent_preferences_to_active_host();
                self.sync_desktop_origin_policy_to_extension();
                self.sync_browser_settings_view(cx);
                if prev_keepalive != next.session_keepalive {
                    self.refresh_keepalive_sites_snapshot(cx);
                }
                if next.sync.sync_enabled && prev_sync != next.sync {
                    self.trigger_browser_sync_now(true, false, cx);
                } else {
                    self.schedule_debounced_browser_sync(
                        crate::views::browser::BrowserDataMutationKind::Settings,
                        cx,
                    );
                }
            }
            SettingsBrowserEvent::SyncBrowserNow => {
                self.trigger_browser_sync_now(true, true, cx);
            }
            SettingsBrowserEvent::EnableAccountAutoSync => {
                self.enable_account_auto_sync_from_settings(cx);
            }
            SettingsBrowserEvent::OpenLoginForSync => {
                self.open_login_modal(None, None, cx);
            }
            SettingsBrowserEvent::OpenPrivacyVaultSettings => {
                self.navigate_settings_to(
                    crate::views::settings::SettingsSectionType::PrivacySecurity,
                    cx,
                );
            }
            SettingsBrowserEvent::RefreshAllKeepAliveSessions => {
                self.run_keepalive_pass_async(None, true, true, cx);
            }
            SettingsBrowserEvent::RefreshSingleKeepAliveSite {
                profile_id,
                site_domain,
            } => {
                self.run_keepalive_pass_async(
                    Some((profile_id.clone(), site_domain.clone())),
                    true,
                    true,
                    cx,
                );
            }
            SettingsBrowserEvent::ToggleKeepAliveSitePaused {
                profile_id,
                site_domain,
            } => {
                self.toggle_keepalive_site_paused(profile_id, site_domain, cx);
            }
            SettingsBrowserEvent::DownloadOrStartEngine => {
                let host = self.ensure_cef_host();
                let handle = self.client.runtime().handle().clone();
                self.bot_browser.browser_settings_notice = None;
                host.start_install(&handle);
                self.sync_browser_settings_view(cx);
                self.start_browser_status_poller(cx);
            }
            SettingsBrowserEvent::RestartEngine => {
                let host = self.ensure_cef_host();
                self.bot_browser.browser_settings_notice = None;
                host.restart_engine();
                self.sync_browser_settings_view(cx);
                self.start_browser_status_poller(cx);
            }
            SettingsBrowserEvent::ReinstallEngine => {
                let host = self.ensure_cef_host();
                let handle = self.client.runtime().handle().clone();
                self.bot_browser.browser_settings_notice = Some((
                    false,
                    if is_zh {
                        "正在清理旧引擎并重新下载校验安装…".to_string()
                    } else {
                        "Cleaning existing engine and downloading a fresh verified copy…"
                            .to_string()
                    },
                ));
                host.reinstall_engine(&handle);
                self.sync_browser_settings_view(cx);
                self.start_browser_status_poller(cx);
            }
            SettingsBrowserEvent::UninstallEngine => {
                let host = self.ensure_cef_host();
                match host.uninstall_engine() {
                    Ok(()) => {
                        self.bot_browser.browser_cookie_count = None;
                        self.sync_native_browser_backend_factory(cx);
                        if let Some(ref bw) = self.browser_workspace {
                            let use_wk = self.effective_prefers_native_wkwebview();
                            bw.update(cx, |w, wcx| {
                                if use_wk {
                                    #[cfg(target_os = "macos")]
                                    w.set_engine_kind(
                                        crate::views::browser::BrowserEngineKind::WkWebView,
                                        wcx,
                                    );
                                    #[cfg(not(target_os = "macos"))]
                                    w.set_engine_kind(
                                        crate::views::browser::BrowserEngineKind::RustCdp,
                                        wcx,
                                    );
                                } else {
                                    w.set_engine_kind(
                                        crate::views::browser::BrowserEngineKind::RustCdp,
                                        wcx,
                                    );
                                }
                            });
                        }
                        self.sync_side_browser_pane_from_workspace(cx);
                        self.bot_browser.browser_settings_notice = Some((
                            false,
                            if is_zh {
                                "已卸载内置浏览器引擎，你的书签/历史/Cookie 配置已保留。"
                                    .to_string()
                            } else {
                                "Browser engine uninstalled. Your history, cookies, and site permissions were kept.".to_string()
                            },
                        ));
                    }
                    Err(err) => {
                        self.bot_browser.browser_settings_notice = Some((
                            true,
                            if is_zh {
                                format!("卸载引擎失败：{err}")
                            } else {
                                format!("Failed to uninstall engine: {err}")
                            },
                        ));
                    }
                }
                self.sync_browser_settings_view(cx);
            }
            SettingsBrowserEvent::OpenBrowserWorkspace => {
                self.cleanup_settings_panel_if_active(cx);
                let _ = self.open_browser_full_view_for_tab(None, cx);
            }
            SettingsBrowserEvent::RefreshState => {
                self.bot_browser.browser_settings_notice = None;
                self.refresh_browser_settings_async(cx);
            }
            SettingsBrowserEvent::ImportBrowserProfile {
                browser_id,
                browser_name,
                profile_id,
                profile_name,
            } => {
                let host = self.ensure_cef_host();
                let bid = browser_id.clone();
                let bname = browser_name.clone();
                let pid = profile_id.clone();
                let pname = profile_name.clone();
                let tokio_handle = self.client.runtime().handle().clone();
                self.bot_browser.browser_settings_busy = Some(if is_zh {
                    format!("正在从 {bname} 导入…")
                } else {
                    format!("Importing from {bname}…")
                });
                self.sync_browser_settings_view(cx);

                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let (tx, rx) = futures::channel::oneshot::channel();
                    tokio_handle.spawn(async move {
                        let res = tokio::task::spawn_blocking(move || {
                            let sources = bot_browser::engine::discover_external_browsers();
                            let source = sources
                                .into_iter()
                                .find(|s| s.id == bid)
                                .ok_or_else(|| format!("Browser '{bname}' not found"))?;
                            let profile = source
                                .profiles
                                .into_iter()
                                .find(|p| p.id == pid)
                                .ok_or_else(|| format!("Profile '{pname}' not found"))?;
                            let hist_count = host.import_history_from_browser_profile(
                                &profile,
                                source.engine,
                                2000,
                            )?;
                            Ok::<(usize, String), String>((hist_count, bname))
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("import task failed: {e}")));
                        let _ = tx.send(res);
                    });
                    if let Ok(result) = rx.await {
                        let _ = weak.update(app, |shell, cx| {
                            shell.bot_browser.browser_settings_busy = None;
                            let is_zh = shell.active_lang_id().starts_with("zh");
                            let imported_count = result.as_ref().map(|(c, _)| *c).unwrap_or(0);
                            shell.bot_browser.browser_settings_notice = Some(match result {
                                Ok((count, bname)) => (
                                    false,
                                    if is_zh {
                                        format!("已从 {bname} 安全只读导入 {count} 条浏览历史。")
                                    } else {
                                        format!("Imported {count} history entries from {bname}.")
                                    },
                                ),
                                Err(err) => (
                                    true,
                                    if is_zh {
                                        format!("导入失败：{err}")
                                    } else {
                                        format!("Import failed: {err}")
                                    },
                                ),
                            });
                            if imported_count > 0 {
                                if let Some(ref bw) = shell.browser_workspace {
                                    bw.update(cx, |w, wcx| {
                                        w.hydrate_history_from_store(wcx);
                                    });
                                }
                                shell.schedule_debounced_browser_sync(
                                    crate::views::browser::BrowserDataMutationKind::ImportedData,
                                    cx,
                                );
                            }
                            shell.sync_browser_settings_view(cx);
                        });
                    }
                })
                .detach();
            }
            SettingsBrowserEvent::ImportCookieFile => {
                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: None,
                });
                let host = self.ensure_cef_host();
                let user_browser_dir = self
                    .ensure_fabushi_harness()
                    .bot_browser_dir(self.session_sync.user_id);
                let prefers_wk = self.effective_prefers_native_wkwebview();
                #[cfg(target_os = "macos")]
                let wk_backend_opt: Option<Arc<dyn bot_browser::BrowserSessionBackend>> =
                    if prefers_wk {
                        let bw = self.ensure_browser_workspace_background(cx);
                        let active_key = bw.read(cx).active_wkwebview_tab_key();
                        bw.update(cx, |w, wcx| {
                            w.ensure_wkwebview_tab_for_bot_session(&active_key, wcx).ok()
                        })
                    } else {
                        None
                    };
                #[cfg(not(target_os = "macos"))]
                let wk_backend_opt: Option<Arc<dyn bot_browser::BrowserSessionBackend>> = {
                    let _ = prefers_wk;
                    None
                };
                let tokio_handle = self.client.runtime().handle().clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let Ok(Ok(Some(paths))) = rx.await else {
                        return;
                    };
                    let Some(path) = paths.into_iter().next() else {
                        return;
                    };
                    let _ = weak.update(app, |shell, cx| {
                        let is_zh = shell.active_lang_id().starts_with("zh");
                        shell.bot_browser.browser_settings_busy = Some(if is_zh {
                            "正在导入 Cookie 文件…".to_string()
                        } else {
                            "Importing cookie file…".to_string()
                        });
                        shell.sync_browser_settings_view(cx);
                    });
                    let (tx, done_rx) = futures::channel::oneshot::channel();
                    tokio_handle.spawn(async move {
                        let parsed = tokio::task::spawn_blocking(move || {
                            bot_browser::engine::parse_cookie_file_to_wire(&path)
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("parse task failed: {e}")));
                        let out = match parsed {
                            Ok(cookies) if cookies.is_empty() => {
                                Err("no valid cookies found in file".to_string())
                            }
                            Ok(cookies) => {
                                let converted_all: Vec<bot_browser::BrowserCookie> = cookies
                                    .iter()
                                    .map(BrowserWorkspace::wire_cookie_to_browser_cookie)
                                    .collect();
                                // Also persist imported cookies into the user-scoped default profile
                                // store so cloud sync and cold WKWebView starts preserve them.
                                {
                                    let dir_persist = user_browser_dir.clone();
                                    let cookies_persist = converted_all.clone();
                                    let _ = tokio::task::spawn_blocking(move || {
                                        let store = bot_browser::BrowserProfileStore::new(&dir_persist);
                                        let mut merged = store
                                            .load_cookies("default", None)
                                            .unwrap_or_default();
                                        let now_secs = chrono::Utc::now().timestamp();
                                        let now_ms = current_epoch_ms();
                                        let imported_payload =
                                            bot_browser::browser_sync::BrowserSessionSyncPayload {
                                                schema_version: bot_browser::browser_sync::BROWSER_SYNC_SCHEMA_VERSION,
                                                cookies: cookies_persist,
                                                local_storage: std::collections::BTreeMap::new(),
                                                cleared_before_ms: 0,
                                                updated_at_ms: now_ms,
                                            };
                                        let existing_payload =
                                            bot_browser::browser_sync::BrowserSessionSyncPayload {
                                                schema_version: bot_browser::browser_sync::BROWSER_SYNC_SCHEMA_VERSION,
                                                cookies: std::mem::take(&mut merged),
                                                local_storage: std::collections::BTreeMap::new(),
                                                cleared_before_ms: 0,
                                                updated_at_ms: now_ms.saturating_sub(1),
                                            };
                                        let combined =
                                            bot_browser::browser_sync::merge_session_payloads(
                                                &existing_payload,
                                                &imported_payload,
                                                now_secs,
                                            );
                                        let _ = store.save_cookies(
                                            "default",
                                            None,
                                            &combined.cookies,
                                        );
                                    })
                                    .await;
                                }
                                let mut wk_imported: Option<usize> = None;
                                if let Some(ref wk_backend) = wk_backend_opt {
                                    if let Ok(n) = wk_backend.import_cookies(&converted_all).await {
                                        wk_imported = Some(n);
                                    }
                                }
                                if !prefers_wk && !host.is_connected() && host.is_installed() {
                                    let host_conn = Arc::clone(&host);
                                    let _ = tokio::task::spawn_blocking(move || {
                                        host_conn.ensure_connected()
                                    })
                                    .await;
                                }
                                if host.is_connected() {
                                    let cef_res =
                                        host.import_profile_cookies_async(cookies).await;
                                    match (wk_imported, cef_res) {
                                        (Some(n), _) => Ok(n as u32),
                                        (None, res) => res,
                                    }
                                } else if let Some(n) = wk_imported {
                                    Ok(n as u32)
                                } else {
                                    Ok(converted_all.len() as u32)
                                }
                            }
                            Err(err) => Err(err),
                        };
                        let _ = tx.send(out);
                    });
                    if let Ok(res) = done_rx.await {
                        let _ = weak.update(app, |shell, cx| {
                            shell.bot_browser.browser_settings_busy = None;
                            let is_zh = shell.active_lang_id().starts_with("zh");
                            let imported_ok = res.as_ref().map(|n| *n > 0).unwrap_or(false);
                            shell.bot_browser.browser_settings_notice = Some(match res {
                                Ok(n) => (
                                    false,
                                    if is_zh {
                                        format!("已成功导入 {n} 个 Cookie。")
                                    } else {
                                        format!("Imported {n} cookies.")
                                    },
                                ),
                                Err(err) => (
                                    true,
                                    if is_zh {
                                        format!("导入 Cookie 失败：{err}")
                                    } else {
                                        format!("Cookie import failed: {err}")
                                    },
                                ),
                            });
                            if imported_ok {
                                shell.schedule_debounced_browser_sync(
                                    crate::views::browser::BrowserDataMutationKind::ImportedData,
                                    cx,
                                );
                            }
                            shell.refresh_browser_settings_async(cx);
                        });
                    }
                })
                .detach();
            }
            SettingsBrowserEvent::SetSitePermission {
                origin,
                permission,
                setting,
            } => {
                let host = self.ensure_cef_host();
                host.set_site_permission(origin, *permission, *setting);
                self.sync_browser_settings_view(cx);
                self.schedule_debounced_browser_sync(
                    crate::views::browser::BrowserDataMutationKind::Settings,
                    cx,
                );
            }
            SettingsBrowserEvent::RemoveSitePermission { origin, permission } => {
                let host = self.ensure_cef_host();
                host.remove_site_permission(origin, *permission);
                self.sync_browser_settings_view(cx);
                self.schedule_debounced_browser_sync(
                    crate::views::browser::BrowserDataMutationKind::Settings,
                    cx,
                );
            }
            SettingsBrowserEvent::ClearHistoryOnly => {
                let host = self.ensure_cef_host();
                let _ = host.clear_history();
                if let Some(ref bw) = self.browser_workspace {
                    bw.update(cx, |w, wcx| {
                        w.session.history.clear();
                        wcx.notify();
                    });
                }
                self.bot_browser.browser_settings_notice = Some((
                    false,
                    if is_zh {
                        "已清除内置浏览器历史记录。".to_string()
                    } else {
                        "Cleared built-in browser history.".to_string()
                    },
                ));
                self.sync_browser_settings_view(cx);
                self.trigger_browser_sync_now(true, false, cx);
            }
            SettingsBrowserEvent::ClearAllBrowsingData => {
                let host = self.ensure_cef_host();
                let user_browser_dir = self
                    .ensure_fabushi_harness()
                    .bot_browser_dir(self.session_sync.user_id);
                let tokio_handle = self.client.runtime().handle().clone();
                self.bot_browser.browser_settings_busy = Some(if is_zh {
                    "正在清除所有浏览数据…".to_string()
                } else {
                    "Clearing browsing data…".to_string()
                });
                self.sync_browser_settings_view(cx);

                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let (tx, rx) = futures::channel::oneshot::channel();
                    tokio_handle.spawn(async move {
                        let res = host.clear_browsing_data_async().await;
                        let _ = tokio::task::spawn_blocking(move || {
                            let store = bot_browser::BrowserProfileStore::new(&user_browser_dir);
                            let _ = store.save_cookies("default", None, &[]);
                            let empty_ls = std::collections::BTreeMap::new();
                            let _ = store.save_local_storage("default", None, &empty_ls);
                        })
                        .await;
                        let _ = tx.send(res);
                    });
                    if let Ok(res) = rx.await {
                        let _ = weak.update(app, |shell, cx| {
                            shell.bot_browser.browser_settings_busy = None;
                            shell.bot_browser.browser_session_cleared_before_ms =
                                current_epoch_ms();
                            shell.bot_browser.browser_synced_cookies_count = 0;
                            if let Some(ref bw) = shell.browser_workspace {
                                bw.update(cx, |w, wcx| {
                                    w.session.history.clear();
                                    w.clear_synced_local_storage_cache();
                                    wcx.notify();
                                });
                            }
                            let is_zh = shell.active_lang_id().starts_with("zh");
                            let cleared_ok = res.is_ok();
                            shell.bot_browser.browser_settings_notice = Some(match res {
                                Ok(_) => (
                                    false,
                                    if is_zh {
                                        "已清除 Cookie、缓存与浏览历史（已保存的站点权限已保留）。"
                                            .to_string()
                                    } else {
                                        "Cleared cookies, cache, and history (saved site permissions kept)."
                                            .to_string()
                                    },
                                ),
                                Err(err) => (
                                    true,
                                    if is_zh {
                                        format!("清除浏览数据失败：{err}")
                                    } else {
                                        format!("Failed clearing browsing data: {err}")
                                    },
                                ),
                            });
                            if cleared_ok {
                                shell.trigger_browser_sync_now(true, false, cx);
                            }
                            shell.refresh_browser_settings_async(cx);
                        });
                    }
                })
                .detach();
            }
            SettingsBrowserEvent::CopyDiagnostics => {
                let host = self.ensure_cef_host();
                let diag = host.engine_diagnostics();
                let sock_str = diag
                    .socket_path
                    .as_ref()
                    .map(|p| {
                        format!(
                            "{} ({}/{} bytes)",
                            p.display(),
                            p.as_os_str().len(),
                            bot_browser::engine::SOCKET_PATH_MAX
                        )
                    })
                    .unwrap_or_else(|| "<none>".to_string());
                let report = format!(
                    "Fabushi Browser Engine Diagnostics\n\
                     - App Version: v{}\n\
                     - Expected Engine: CEF {} ({})\n\
                     - Status: {:?}\n\
                     - Installed: {} (env_override={}, disk_bytes={})\n\
                     - Install Dir: {}\n\
                     - Executable: {}\n\
                     - Profile Dir: {} (temporary={}, fallback_reason={})\n\
                     - IPC Socket: {}\n\
                     - Host Log: {}\n\
                     - Stderr Log: {}\n\
                     - Chromium Major: {} | PID: {} | Tabs: {} | History: {} | Permissions: {}\n\
                     - Recent Stderr: {}\n",
                    crate::app::updater::CURRENT_APP_VERSION,
                    diag.install_info.expected_version,
                    diag.install_info.target_key.as_deref().unwrap_or("unknown"),
                    diag.status,
                    diag.install_info.installed,
                    diag.install_info.is_env_override,
                    diag.install_info.disk_bytes,
                    diag.install_info
                        .install_dir
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "<none>".to_string()),
                    diag.install_info
                        .executable
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "<none>".to_string()),
                    diag.profile_dir.display(),
                    diag.profile_temporary,
                    diag.profile_fallback_reason.as_deref().unwrap_or("<none>"),
                    sock_str,
                    diag.host_log_path.display(),
                    diag.stderr_log_path.display(),
                    diag.chromium_major,
                    diag.engine_pid,
                    diag.tab_count,
                    diag.history_count,
                    diag.permission_count,
                    diag.recent_stderr.as_deref().unwrap_or("<empty>"),
                );
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(report));
                let msg = if is_zh {
                    "已复制浏览器引擎诊断报告到剪贴板。".to_string()
                } else {
                    "Copied browser engine diagnostics to clipboard.".to_string()
                };
                self.bot_browser.browser_settings_notice = Some((false, msg.clone()));
                self.show_non_chat_toast(msg, 2400, cx);
                self.sync_browser_settings_view(cx);
            }
            SettingsBrowserEvent::RotateExtensionBridgeSecret
            | SettingsBrowserEvent::EmergencyStopExtension
            | SettingsBrowserEvent::ResolveExtensionApproval { .. }
            | SettingsBrowserEvent::AnswerExtensionSignIn { .. }
            | SettingsBrowserEvent::DenyExtensionSignIn { .. }
            | SettingsBrowserEvent::ClearExtensionSignInSnooze
            | SettingsBrowserEvent::CopyExtensionNativeManifest => {
                let _ = self.handle_extension_settings_event(ev, cx);
            }
            SettingsBrowserEvent::CreateFingerprintProfile { template_id, name } => {
                if let Some(mgr) = self.ensure_fingerprint_profile_manager(cx) {
                    let existing_len = mgr.list_profiles().map(|v| v.len()).unwrap_or(0);
                    let hue = crate::views::browser::fingerprint_state::FINGERPRINT_HUE_SWATCHES
                        [existing_len
                            % crate::views::browser::fingerprint_state::FINGERPRINT_HUE_SWATCHES
                                .len()];
                    let badge = browser_policy::find_template(template_id)
                        .map(|t| {
                            crate::views::browser::fingerprint_state::os_badge_for_template(
                                t.id,
                                t.os_family,
                            )
                        })
                        .unwrap_or_else(|| template_id.clone());
                    let resolved_name = name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("{badge} #{}", existing_len + 1));
                    match mgr.create_profile(bot_browser::CreateFingerprintProfileInput {
                        name: Some(resolved_name.clone()),
                        template_id: Some(template_id.clone()),
                        color_hue: Some(hue),
                        bot_accessible: Some(true),
                        auto_from_proxy: Some(true),
                        ..Default::default()
                    }) {
                        Ok(_) => {
                            if let Some(ref bw) = self.browser_workspace {
                                bw.update(cx, |w, wcx| w.refresh_fingerprint_profiles(wcx));
                            }
                            self.schedule_debounced_browser_sync(
                                crate::views::browser::BrowserDataMutationKind::Settings,
                                cx,
                            );
                            self.bot_browser.browser_settings_notice = Some((
                                false,
                                if is_zh {
                                    format!("已创建指纹环境「{resolved_name}」。")
                                } else {
                                    format!("Created fingerprint profile \"{resolved_name}\".")
                                },
                            ));
                        }
                        Err(err) => {
                            self.bot_browser.browser_settings_notice = Some((
                                true,
                                if is_zh {
                                    format!("创建指纹环境失败：{err}")
                                } else {
                                    format!("Failed creating fingerprint profile: {err}")
                                },
                            ));
                        }
                    }
                }
                self.sync_browser_settings_view(cx);
            }
            SettingsBrowserEvent::SelectDefaultFingerprintProfile(pid_opt) => {
                self.bot_browser.default_fingerprint_profile_id = pid_opt.clone();
                self.bot_browser.browser_settings_notice = Some((
                    false,
                    match pid_opt {
                        Some(_) => if is_zh {
                            "已设为默认指纹环境。".to_string()
                        } else {
                            "Updated default fingerprint profile.".to_string()
                        },
                        None => if is_zh {
                            "已恢复为标准默认浏览环境。".to_string()
                        } else {
                            "Restored standard default browser profile.".to_string()
                        },
                    },
                ));
                self.sync_browser_settings_view(cx);
            }
            SettingsBrowserEvent::AuditFingerprintProfile(pid) => {
                if let Some(mgr) = self.ensure_fingerprint_profile_manager(cx) {
                    match mgr.audit_profile(pid, None, None) {
                        Ok(report) => {
                            if let Some(ref bw) = self.browser_workspace {
                                let pid_cl = pid.clone();
                                let rep_cl = report.clone();
                                bw.update(cx, |w, wcx| {
                                    w.fingerprint.set_profile_audit(&pid_cl, rep_cl);
                                    wcx.notify();
                                });
                            }
                            self.bot_browser.browser_settings_notice = Some((
                                report.score < 70,
                                if is_zh {
                                    format!(
                                        "一致性自检得分：{}/100（{} 项检查提示）。",
                                        report.score,
                                        report.findings.len()
                                    )
                                } else {
                                    format!(
                                        "Consistency audit score: {}/100 ({} findings).",
                                        report.score,
                                        report.findings.len()
                                    )
                                },
                            ));
                        }
                        Err(err) => {
                            self.bot_browser.browser_settings_notice = Some((true, err.to_string()));
                        }
                    }
                }
                self.sync_browser_settings_view(cx);
            }
            SettingsBrowserEvent::DeleteFingerprintProfile(pid) => {
                if let Some(ref bw) = self.browser_workspace {
                    let pid_cl = pid.clone();
                    bw.update(cx, |w, wcx| w.delete_fingerprint_profile(&pid_cl, wcx));
                } else {
                    if let Some(mgr) = self.ensure_fingerprint_profile_manager(cx) {
                        let _ = mgr.delete_profile(pid, true);
                    }
                    self.push_deleted_fingerprint_profile_tombstones(pid.clone(), cx);
                }
                if self
                    .bot_browser
                    .default_fingerprint_profile_id
                    .as_deref()
                    == Some(pid.as_str())
                {
                    self.bot_browser.default_fingerprint_profile_id = None;
                }
                self.bot_browser.browser_settings_notice = Some((
                    false,
                    if is_zh {
                        "已删除该指纹环境及其加密代理凭据与云端同步数据。".to_string()
                    } else {
                        "Deleted fingerprint profile, its sealed proxy credentials, and cloud session data.".to_string()
                    },
                ));
                self.sync_browser_settings_view(cx);
            }
            SettingsBrowserEvent::OpenFingerprintStudio { profile_id } => {
                self.cleanup_settings_panel_if_active(cx);
                let bw = self.open_browser_full_view_for_tab(None, cx);
                let pid_opt = profile_id.clone();
                bw.update(cx, |w, wcx| {
                    w.open_fingerprint_studio(
                        pid_opt.as_deref(),
                        crate::views::browser::FingerprintStudioSection::Presets,
                        wcx,
                    );
                });
            }
            SettingsBrowserEvent::OpenFingerprintProfileNewTab(pid) => {
                self.cleanup_settings_panel_if_active(cx);
                let bw = self.open_browser_full_view_for_tab(None, cx);
                let pid_cl = pid.clone();
                bw.update(cx, |w, wcx| {
                    let _ = w.open_new_tab(None, None, false, None, wcx);
                    w.switch_to_fingerprint_profile(&pid_cl, wcx);
                });
            }
            SettingsBrowserEvent::TestFingerprintProxy(pid) => {
                self.cleanup_settings_panel_if_active(cx);
                let bw = self.open_browser_full_view_for_tab(None, cx);
                let pid_cl = pid.clone();
                bw.update(cx, |w, wcx| {
                    w.open_fingerprint_studio(
                        Some(&pid_cl),
                        crate::views::browser::FingerprintStudioSection::Proxy,
                        wcx,
                    );
                    let align = w.fingerprint.auto_align_geo;
                    w.test_fingerprint_proxy(align, wcx);
                });
            }
        }
    }
}

#[cfg(test)]
mod local_routing_tests {
    use super::*;
    use fabushi_proto::miniapp_contracts::{MiniAppEntry, PublicBotSkillSummaryDto};

    #[test]
    fn dual_track_eligibility_allows_public_fabushi_companion_and_blocks_server_only_bots() {
        // Track 1: Non-owned public companion bot (e.g. @fabushi_bot) runs locally by default.
        assert_eq!(
            classify_fabushi_bot_local_eligibility(600_123, true, false, BotExecutionMode::LocalFirst),
            Ok(())
        );
        // Track 1 with explicit per-bot CloudOnly override routes to Cloud.
        assert_eq!(
            classify_fabushi_bot_local_eligibility(600_123, true, false, BotExecutionMode::CloudOnly),
            Err("user_selected_cloud_only")
        );
        // Official default @fabushi_ai_bot (777_000) follows LocalFirst / CloudOnly preference.
        assert_eq!(
            classify_fabushi_bot_local_eligibility(
                OFFICIAL_DEFAULT_BOT_USER_ID,
                true,
                false,
                BotExecutionMode::LocalFirst,
            ),
            Ok(())
        );
        assert_eq!(
            classify_fabushi_bot_local_eligibility(
                OFFICIAL_DEFAULT_BOT_USER_ID,
                true,
                false,
                BotExecutionMode::CloudOnly,
            ),
            Err("user_selected_cloud_only")
        );
        // Track 2 exclusions: @BotFather, @CreatorStudioBot, standard bots, coding agent bots.
        assert_eq!(
            classify_fabushi_bot_local_eligibility(
                BOTFATHER_USER_ID as i64,
                true,
                false,
                BotExecutionMode::LocalFirst,
            ),
            Err("server_managed_botfather")
        );
        assert_eq!(
            classify_fabushi_bot_local_eligibility(
                CREATOR_STUDIO_BOT_USER_ID,
                true,
                false,
                BotExecutionMode::LocalFirst,
            ),
            Err("server_managed_creator_studio")
        );
        assert_eq!(
            classify_fabushi_bot_local_eligibility(600_999, false, false, BotExecutionMode::LocalFirst),
            Err("standard_external_bot")
        );
        assert_eq!(
            classify_fabushi_bot_local_eligibility(600_888, true, true, BotExecutionMode::LocalFirst),
            Err("coding_agent_runtime")
        );
    }

    #[test]
    fn sync_public_bot_bundle_hydrates_skills_cloud_kv_and_miniapp_directives() {
        let engine = fabushi_agent::hermes::HermesEngine::in_memory().expect("in-memory engine");
        let mut cloud_kv = BTreeMap::new();
        cloud_kv.insert("last_sutra".to_string(), "金刚经".to_string());
        let bundle = PublicBotRuntimeBundleDto {
            bot_user_id: 600_123,
            owner_user_id: 1,
            agent_id: "fabushi-bot".to_string(),
            username: "fabushi_bot".to_string(),
            display_name: "全球法布施".to_string(),
            system_prompt: Some("You are the official Global Dharma companion assistant.".to_string()),
            skills: vec![PublicBotSkillSummaryDto {
                name: "dharma_guide".to_string(),
                description: "Guide users to send sutras via the companion Mini App".to_string(),
                content: "Always call webmcp_discover before triggering a dharma transfer.".to_string(),
                tags: vec!["dharma".to_string()],
                category: "user".to_string(),
            }],
            companion_apps: vec![MiniAppEntry {
                app_id: "com.fabushi.global-dharma".to_string(),
                bot_user_id: 600_123,
                bot_username: "fabushi_bot".to_string(),
                short_name: "fabushi".to_string(),
                title: "全球法布施".to_string(),
                icon_emoji: "🪷".to_string(),
                ..Default::default()
            }],
            cloud_kv,
            ..Default::default()
        };

        let (sp, sections) = sync_public_bot_bundle_into_engine(&engine, &bundle);
        assert_eq!(
            sp.as_deref(),
            Some("You are the official Global Dharma companion assistant.")
        );
        assert!(sections.iter().any(|s| s.contains("Companion Mini App CloudStorage") && s.contains("金刚经")));
        assert!(sections.iter().any(|s| s.contains("Companion Mini App Directives") && s.contains("/miniapps/fabushi_bot/fabushi")));
        assert!(
            engine
                .skills()
                .skills_list(None)
                .iter()
                .any(|d| d.frontmatter.name == "dharma_guide")
        );
    }

    #[test]
    fn workflow_run_summary_prefers_latest_ai_response_then_stdout_then_metrics() {
        let make_trace = |node_id: &str,
                          output: Option<serde_json::Value>,
                          stdout_preview: Option<&str>| {
            fabushi_harness::workflows::NodeExecutionTrace {
                node_id: node_id.to_string(),
                node_kind: "ai_step".to_string(),
                status: "completed".to_string(),
                started_at_ms: 1000,
                finished_at_ms: 1200,
                duration_ms: 200,
                attempts: 1,
                exit_code: None,
                stdout_preview: stdout_preview.map(str::to_string),
                stderr_preview: None,
                output,
                screenshot_path: None,
                checkpoint_reason: None,
                error: None,
                llm_tokens_used: 42,
            }
        };
        let make_report = |traces: Vec<fabushi_harness::workflows::NodeExecutionTrace>| {
            fabushi_harness::workflows::WorkflowRunReport {
                run_id: "run_1".to_string(),
                workflow_id: "wf_1".to_string(),
                runtime: "fabushi_internal".to_string(),
                status: fabushi_harness::workflows::WorkflowRunStatus::Completed,
                dry_run: false,
                trigger_source: "schedule".to_string(),
                llm_tokens_used: 88,
                steps_executed: traces.len(),
                steps_skipped: 0,
                steps_replayed_from_checkpoint: 0,
                started_at_ms: 1000,
                finished_at_ms: Some(1500),
                duration_ms: 500,
                step_outputs: BTreeMap::new(),
                traces,
                pending_takeover: None,
                pending_approval_reason: None,
                pending_event_key: None,
                resume_after_ms: None,
                next_run_at_ms: None,
                error: None,
                self_heal_proposal: None,
            }
        };

        let report_ai = make_report(vec![
            make_trace("n1", None, Some("earlier stdout")),
            make_trace(
                "n2",
                Some(serde_json::json!({ "response": "  今日简报：\n\t共发现 3 条重要邮件  " })),
                Some("ignored stdout"),
            ),
        ]);
        assert_eq!(
            extract_workflow_run_summary(&report_ai),
            "今日简报： 共发现 3 条重要邮件"
        );

        let report_stdout = make_report(vec![make_trace(
            "n1",
            Some(serde_json::json!({ "ok": true })),
            Some("  synced 12 items\n  cleanly  "),
        )]);
        assert_eq!(
            extract_workflow_run_summary(&report_stdout),
            "synced 12 items cleanly"
        );

        let report_fallback = make_report(Vec::new());
        assert_eq!(
            extract_workflow_run_summary(&report_fallback),
            "fabushi_internal · 88 Token · 500ms"
        );

        let long_text = "a".repeat(200);
        let report_long = make_report(vec![make_trace(
            "n1",
            Some(serde_json::json!({ "response": long_text })),
            None,
        )]);
        let truncated = extract_workflow_run_summary(&report_long);
        assert!(truncated.ends_with('…'));
        assert_eq!(truncated.chars().count(), 161);
    }

    #[test]
    fn tool_activity_helpers_classify_format_and_match_active_bot() {
        assert_eq!(
            classify_tool_activity_kind("memory_add"),
            BotActivityKind::Memory
        );
        assert_eq!(
            classify_tool_activity_kind("honcho_recall"),
            BotActivityKind::Memory
        );
        assert_eq!(
            classify_tool_activity_kind("skill_create"),
            BotActivityKind::Skill
        );
        assert_eq!(
            classify_tool_activity_kind("workflow_manage"),
            BotActivityKind::Workflow
        );
        assert_eq!(
            classify_tool_activity_kind("cronjob_manage"),
            BotActivityKind::Routine
        );
        assert_eq!(
            classify_tool_activity_kind("routine_run"),
            BotActivityKind::Routine
        );
        assert_eq!(
            classify_tool_activity_kind("terminal"),
            BotActivityKind::Tool
        );

        assert_eq!(
            format_completed_tool_activity_title(Some("正在读取 Gmail 邮件"), "gmail_read"),
            "读取 Gmail 邮件"
        );
        assert_eq!(
            format_completed_tool_activity_title(Some("Running browser navigation"), "browser_go"),
            "browser navigation"
        );
        assert_eq!(
            format_completed_tool_activity_title(None, "web_search"),
            "web_search"
        );

        assert_eq!(
            extract_tool_output_activity_snippet(
                r#"{"ok": true, "summary": "Created daily brief workflow"}"#,
                140
            ),
            "Created daily brief workflow"
        );
        assert_eq!(
            extract_tool_output_activity_snippet(r#"{"ok": true, "items": [1, 2, 3]}"#, 140),
            ""
        );
        assert_eq!(
            extract_tool_output_activity_snippet("[INFO] Build passed\nwith 0 warnings", 140),
            "[INFO] Build passed with 0 warnings"
        );

        let fab = FabushiBotSummaryDto {
            bot_user_id: 777_000,
            agent_id: "fabushi-ai-bot".to_string(),
            ..Default::default()
        };
        assert!(active_bot_matches_target(&fab, "777000"));
        assert!(active_bot_matches_target(&fab, "bot-777000"));
        assert!(active_bot_matches_target(&fab, "bot_777000"));
        assert!(active_bot_matches_target(&fab, "fabushi-ai-bot"));
        assert!(!active_bot_matches_target(&fab, "999001"));
    }

    #[test]
    fn local_host_node_id_and_execution_surface_prompt_are_prebound() {
        assert_eq!(
            resolve_local_host_computer_node_id(Some(100500), "dev-ts-90679b1f5f70b7bc"),
            "local:100500:dev-ts-90679b1f5f70b7bc"
        );
        assert_eq!(
            resolve_local_host_computer_node_id(None, "dev-ts-90679b1f5f70b7bc"),
            "local:dev-ts-90679b1f5f70b7bc"
        );
        assert_eq!(
            resolve_local_host_computer_node_id(Some(100500), "  "),
            "local:desktop"
        );
        let section = build_local_desktop_host_context_section(
            "macos",
            "aarch64",
            "local:100500:dev-ts-90679b1f5f70b7bc",
        );
        assert!(section.contains("local_desktop"));
        assert!(section.contains("macos/aarch64"));
        assert!(section.contains("local:100500:dev-ts-90679b1f5f70b7bc"));
        assert!(section.contains("browser_navigate"));
        assert!(section.contains("browser_tabs"));
        assert!(section.contains("computer_windows"));
        assert!(LOCAL_BOOTSTRAP_PENDING_REASON_ZH.contains("初始化"));
    }
}
