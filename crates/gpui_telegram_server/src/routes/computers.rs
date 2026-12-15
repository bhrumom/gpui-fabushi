use crate::db::ServerDatabase;
use crate::db::computer_store::{
    DEFAULT_SANDBOX_NODE_ID, decrypt_computer_secret, parse_cloud_auth_method,
    resolve_computer_master_key, resolve_computer_master_key_strict,
};
use crate::db::schema::UserRecord;
use crate::routes::{
    err_resp,
    hermes::{load_bot_persona_config, save_bot_persona_kv},
    map_telegram_err,
};
use crate::server::{AppState, AuthBearer};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use base64::Engine as _;
use fabushi_harness::computer_use::{
    CapturePrivacyScope, CuaClockSample, CuaFusionPreflightDecision, CuaFusionSessionController,
    CuaInteractionMode, DrawBoardItem, InstantFrameSize, InstantIntentKind, InstantPointer,
    parse_draw_color,
};
use gpui_telegram_agent::computer::cloud_bridge::{
    AgentCloudServerConfigInput, AgentComputerExecInput, AgentComputerExecOutput,
    AgentComputerNodeSummary, BoxFuture, ComputerCloudProvider, redact_cloud_secrets,
};
use gpui_telegram_core::error::{Result as CoreResult, TelegramError};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::computer_contracts::{
    ActionTarget, ApproveComputerCommandRequest, AuthorizedControllerKind, BotComputerProfileDto,
    CapabilityEntryDto, CapturePrivacyScopeDto, CloudAuthMethod, ComputerListResponse,
    ComputerNodeDto, ComputerNodeKind, ComputerRunPolicy, CuaDrawItemDto, CuaDrawRequestDto,
    CuaFusionStateDto, CuaInstantRequestDto, CuaInstantResponseDto, CuaInteractionModeDto,
    CuaModeUpdateRequestDto, CuaSixClocksDto, HostCapabilitiesDto, InputDeliveryMode,
    PendingComputerCommandDto, PointerToleranceDto, RegisterLocalComputerRequest,
    RemoteComputerCommandRequest, RemoteComputerCommandResult, RemoteComputerOp, StatePredicateDto,
    UpdateBotComputerRequest, UpdateComputerPolicyRequest, UpsertCloudComputerRequest,
    WindowCaptureMode,
};
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Component, Path as StdPath, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

const LOCAL_APPROVAL_TIMEOUT_SECS: u64 = 90;
const LOCAL_EXEC_TIMEOUT_MS_DEFAULT: u64 = 30_000;
const LOCAL_EXEC_TIMEOUT_MS_MAX: u64 = 120_000;
const LOCAL_EXEC_TIMEOUT_GRACE_MS: u64 = 15_000;
const REMOTE_EXEC_TIMEOUT_MS_DEFAULT: u64 = 30_000;
const REMOTE_EXEC_TIMEOUT_MS_MAX: u64 = 120_000;
const MAX_READ_BYTES_DEFAULT: usize = 65_536;
const MAX_READ_BYTES_CAP: usize = 512 * 1024;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_PENDING_COMMANDS_PER_USER: usize = 64;
const MAX_PENDING_COMMANDS_GLOBAL: usize = 4_096;
const COMMAND_CLAIM_LEASE_MS: i64 = 15_000;
const AGENT_EXEC_TOKEN_ENV: &str = "GPUI_COMPUTER_AGENT_TOKEN";
const FABUSHI_SANDBOX_BACKEND_ENV: &str = "FABUSHI_SANDBOX_BACKEND";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
struct PendingLocalCommandEntry {
    owner_user_id: u64,
    dto: PendingComputerCommandDto,
    claimed_at_ms: Option<i64>,
    dispatched_via_derp_at_ms: Option<i64>,
}

struct PendingCommandWaiter {
    owner_user_id: u64,
    target_device_id: String,
    approved_notify: Arc<tokio::sync::Notify>,
    tx: oneshot::Sender<RemoteComputerCommandResult>,
}

#[derive(Debug)]
struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(prefix: &str) -> std::io::Result<Self> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(Self { path: dir })
    }

    fn path(&self) -> &StdPath {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum AgentExecWireRequest {
    Wrapped {
        operation: RemoteComputerOp,
        #[serde(default)]
        workdir: Option<String>,
        #[serde(default)]
        node_id: Option<String>,
        #[serde(default)]
        command_id: Option<String>,
    },
    Direct(RemoteComputerOp),
}

pub struct ComputerControlService {
    db: Arc<ServerDatabase>,
    pending_commands: Mutex<HashMap<String, PendingLocalCommandEntry>>,
    waiters: Mutex<HashMap<String, PendingCommandWaiter>>,
    master_key: Zeroizing<Vec<u8>>,
    ssrf_allow_private_nets: std::sync::atomic::AtomicBool,
    agent_exec_token: RwLock<Option<String>>,
    tailnet: RwLock<Option<Arc<crate::routes::tailnet::TailnetCoordService>>>,
    gateway_hub: RwLock<Option<std::sync::Weak<crate::ws::GatewayHub>>>,
    approval_timeout_override: RwLock<Option<Duration>>,
    exec_timeout_override: RwLock<Option<Duration>>,
    fusion_controller: Arc<CuaFusionSessionController>,
    fusion_pointer_tolerances: Mutex<HashMap<String, PointerToleranceDto>>,
}

impl ComputerControlService {
    pub fn new(db: Arc<ServerDatabase>) -> Self {
        Self {
            db,
            pending_commands: Mutex::new(HashMap::new()),
            waiters: Mutex::new(HashMap::new()),
            master_key: resolve_computer_master_key(),
            ssrf_allow_private_nets: std::sync::atomic::AtomicBool::new(false),
            agent_exec_token: RwLock::new(None),
            tailnet: RwLock::new(None),
            gateway_hub: RwLock::new(None),
            approval_timeout_override: RwLock::new(None),
            exec_timeout_override: RwLock::new(None),
            fusion_controller: Arc::new(CuaFusionSessionController::new()),
            fusion_pointer_tolerances: Mutex::new(HashMap::new()),
        }
    }

    /// Initializes `ComputerControlService` with a fail-closed master key bound to `data_dir`
    /// (env override -> `0600` key file in `data_dir`, never falling back to a hardcoded secret).
    pub fn new_with_data_dir(
        db: Arc<ServerDatabase>,
        data_dir: Option<&StdPath>,
    ) -> CoreResult<Self> {
        let master_key = resolve_computer_master_key_strict(data_dir)?;
        Ok(Self {
            db,
            pending_commands: Mutex::new(HashMap::new()),
            waiters: Mutex::new(HashMap::new()),
            master_key,
            ssrf_allow_private_nets: std::sync::atomic::AtomicBool::new(false),
            agent_exec_token: RwLock::new(None),
            tailnet: RwLock::new(None),
            gateway_hub: RwLock::new(None),
            approval_timeout_override: RwLock::new(None),
            exec_timeout_override: RwLock::new(None),
            fusion_controller: Arc::new(CuaFusionSessionController::new()),
            fusion_pointer_tolerances: Mutex::new(HashMap::new()),
        })
    }

    pub fn fusion_controller(&self) -> &Arc<CuaFusionSessionController> {
        &self.fusion_controller
    }

    pub fn set_fusion_pointer_tolerance(&self, scoped_sid: &str, tol: PointerToleranceDto) {
        let mut map = self.fusion_pointer_tolerances.lock();
        if map.len() >= 256 && !map.contains_key(scoped_sid) {
            if let Some(evict_key) = map.keys().next().cloned() {
                map.remove(&evict_key);
            }
        }
        map.insert(scoped_sid.to_string(), tol);
    }

    pub fn fusion_pointer_tolerance(&self, scoped_sid: &str) -> PointerToleranceDto {
        self.fusion_pointer_tolerances
            .lock()
            .get(scoped_sid)
            .copied()
            .unwrap_or_default()
    }

    pub fn set_ssrf_allow_private_nets(&self, allow: bool) {
        self.ssrf_allow_private_nets.store(allow, Ordering::Relaxed);
    }

    pub fn ssrf_allow_private_nets(&self) -> bool {
        self.ssrf_allow_private_nets.load(Ordering::Relaxed)
    }

    pub fn set_tailnet_service(&self, svc: Arc<crate::routes::tailnet::TailnetCoordService>) {
        *self.tailnet.write() = Some(svc);
    }

    fn tailnet_service(&self) -> Option<Arc<crate::routes::tailnet::TailnetCoordService>> {
        self.tailnet.read().clone()
    }

    pub fn set_gateway_hub(&self, hub: Arc<crate::ws::GatewayHub>) {
        *self.gateway_hub.write() = Some(Arc::downgrade(&hub));
    }

    fn gateway_hub(&self) -> Option<Arc<crate::ws::GatewayHub>> {
        self.gateway_hub.read().as_ref().and_then(|w| w.upgrade())
    }

    fn effective_approval_timeout(&self) -> Duration {
        self.approval_timeout_override
            .read()
            .unwrap_or(Duration::from_secs(LOCAL_APPROVAL_TIMEOUT_SECS))
    }

    fn local_exec_timeout_for_op(&self, op: &RemoteComputerOp) -> Duration {
        if let Some(ov) = *self.exec_timeout_override.read() {
            return ov;
        }
        let requested_ms = match op {
            RemoteComputerOp::ShellExec { timeout_ms, .. }
            | RemoteComputerOp::VerifyState { timeout_ms, .. } => *timeout_ms,
            _ => None,
        };
        let base_ms = requested_ms
            .unwrap_or(LOCAL_EXEC_TIMEOUT_MS_DEFAULT)
            .clamp(5_000, LOCAL_EXEC_TIMEOUT_MS_MAX);
        Duration::from_millis(base_ms.saturating_add(LOCAL_EXEC_TIMEOUT_GRACE_MS))
    }

    #[cfg(test)]
    pub(crate) fn set_timeout_overrides_for_test(
        &self,
        approval: Option<Duration>,
        exec: Option<Duration>,
    ) {
        *self.approval_timeout_override.write() = approval;
        *self.exec_timeout_override.write() = exec;
    }

    /// Single authoritative DERP/presence enrichment helper shared across REST, MCP, and NetMap.
    pub fn apply_derp_online_override(&self, owner_user_id: u64, dto: &mut ComputerNodeDto) {
        if dto.kind == ComputerNodeKind::LocalDevice {
            let derp_connected = dto.device_id.as_deref().is_some_and(|did| {
                self.tailnet_service()
                    .is_some_and(|t| t.is_device_derp_connected(owner_user_id, did))
            });
            dto.derp_connected = derp_connected;
            if derp_connected {
                dto.online = true;
                dto.relay_mode = Some("derp_relay".to_string());
            } else if dto.online {
                dto.relay_mode = Some("http_fallback".to_string());
            } else {
                dto.relay_mode = Some("offline".to_string());
            }
        }
    }

    /// Lists all computer nodes for `owner_user_id` with authoritative live DERP/presence flags.
    pub fn list_nodes_with_presence(
        &self,
        owner_user_id: u64,
        current_device_id: Option<&str>,
        now_ms: i64,
    ) -> CoreResult<Vec<ComputerNodeDto>> {
        let mut nodes = self
            .db
            .list_computer_nodes(owner_user_id, current_device_id, now_ms)?;
        for dto in &mut nodes {
            self.apply_derp_online_override(owner_user_id, dto);
        }
        Ok(nodes)
    }

    pub fn db(&self) -> &ServerDatabase {
        &self.db
    }

    fn authorize_bot_computer_for_service(&self, user_id: u64, bot_id: u64) -> CoreResult<bool> {
        if bot_id == 0 || i64::try_from(bot_id).is_err() {
            return Err(TelegramError::Validation(
                "bot_id must be a positive integer".to_string(),
            ));
        }
        match self.db.get_user(UserId(bot_id))? {
            Some(u) if u.is_bot => {}
            Some(_) => {
                return Err(TelegramError::Validation(
                    "Target user_id is not a bot account".to_string(),
                ));
            }
            None => {
                return Err(TelegramError::NotFound(
                    "Target bot user not found".to_string(),
                ));
            }
        }
        let is_admin = self
            .db
            .get_user(UserId(user_id))
            .ok()
            .flatten()
            .is_some_and(|u| u.is_support);
        let bot_rec = self.db.get_bot_by_user_id(bot_id as i64).ok().flatten();
        let owns_bot = is_admin
            || bot_rec
                .as_ref()
                .is_some_and(|b| b.owner_user_id == user_id as i64);
        if owns_bot {
            return Ok(true);
        }
        let has_human_owner = bot_rec.as_ref().is_some_and(|b| b.owner_user_id > 0);
        let is_official = bot_id == 777_000
            || bot_id == crate::db::miniapp_store::BOTFATHER_USER_ID
            || bot_rec.as_ref().is_some_and(|b| b.is_official);
        if has_human_owner || is_official {
            return Err(TelegramError::PermissionDenied(
                "Only bot owner or server admin can access or configure this bot's computer profile".to_string(),
            ));
        }
        Ok(false)
    }

    pub fn set_agent_exec_token(&self, token: Option<String>) {
        let normalized = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        *self.agent_exec_token.write() = normalized;
    }

    fn effective_agent_exec_token(&self) -> Option<Zeroizing<String>> {
        if let Some(ref configured) = *self.agent_exec_token.read() {
            if !configured.trim().is_empty() {
                return Some(Zeroizing::new(configured.clone()));
            }
        }
        std::env::var(AGENT_EXEC_TOKEN_ENV)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(Zeroizing::new)
    }

    pub fn master_key_bytes(&self) -> &[u8] {
        &self.master_key
    }

    pub fn pending_approvals_for_device(
        &self,
        owner_user_id: u64,
        device_id: Option<&str>,
    ) -> Vec<PendingComputerCommandDto> {
        let Some(dev) = device_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Vec::new();
        };
        let mut items: Vec<PendingComputerCommandDto> = self
            .pending_commands
            .lock()
            .values()
            .filter(|entry| {
                entry.owner_user_id == owner_user_id
                    && entry.dto.target_device_id == dev
                    && entry.dto.requires_user_approval
                    && !entry.dto.approved
            })
            .map(|entry| entry.dto.clone())
            .collect();
        items.sort_by_key(|d| d.created_at_ms);
        items
    }

    /// Returns unclaimed approved commands (atomically marking them in-flight with `claimed_at_ms`
    /// so overlapping DERP + HTTP polls never double-execute a command) plus unapproved prompts
    /// awaiting host user decision.
    pub fn poll_commands_for_device(
        &self,
        owner_user_id: u64,
        device_id: &str,
    ) -> Vec<PendingComputerCommandDto> {
        let trimmed = device_id.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut guard = self.pending_commands.lock();
        let mut items = Vec::new();
        for entry in guard.values_mut() {
            if entry.owner_user_id != owner_user_id || entry.dto.target_device_id != trimmed {
                continue;
            }
            if entry.dto.requires_user_approval && !entry.dto.approved {
                items.push(entry.dto.clone());
                continue;
            }
            let claim_active = entry
                .claimed_at_ms
                .is_some_and(|ts| now_ms.saturating_sub(ts) < COMMAND_CLAIM_LEASE_MS);
            if claim_active {
                continue;
            }
            entry.claimed_at_ms = Some(now_ms);
            items.push(entry.dto.clone());
        }
        items.sort_by_key(|d| d.created_at_ms);
        items
    }

    pub fn approve_pending_command(
        &self,
        owner_user_id: u64,
        command_id: &str,
        approved: bool,
    ) -> CoreResult<PendingComputerCommandDto> {
        self.approve_pending_command_by_device(owner_user_id, None, command_id, approved)
    }

    pub fn approve_pending_command_by_device(
        &self,
        owner_user_id: u64,
        approver_device_id: Option<&str>,
        command_id: &str,
        approved: bool,
    ) -> CoreResult<PendingComputerCommandDto> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let approver_dev = approver_device_id
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let dto = {
            let mut guard = self.pending_commands.lock();
            let entry = guard.get(command_id).ok_or_else(|| {
                TelegramError::NotFound(format!("Pending command `{command_id}` not found"))
            })?;
            if entry.owner_user_id != owner_user_id {
                return Err(TelegramError::PermissionDenied(
                    "Command does not belong to caller".to_string(),
                ));
            }
            if let Some(dev) = approver_dev {
                // Prevent requester from self-approving its own AskEveryTime command.
                if entry.dto.requires_user_approval
                    && entry.dto.caller_device_id.as_deref() == Some(dev)
                    && entry.dto.target_device_id != dev
                {
                    return Err(TelegramError::PermissionDenied(
                        "Requester device cannot approve its own command".to_string(),
                    ));
                }
                if !entry.dto.target_device_id.is_empty() && entry.dto.target_device_id != dev {
                    return Err(TelegramError::PermissionDenied(
                        "Only the target host device can approve or deny this command".to_string(),
                    ));
                }
            } else if entry.dto.requires_user_approval && !entry.dto.target_device_id.is_empty() {
                return Err(TelegramError::PermissionDenied(
                    "Verified target device identity (X-Device-Id) is required to approve this command"
                        .to_string(),
                ));
            }

            if approved {
                let entry_mut = guard.get_mut(command_id).ok_or_else(|| {
                    TelegramError::NotFound(format!("Pending command `{command_id}` not found"))
                })?;
                entry_mut.dto.approved = true;
                entry_mut.claimed_at_ms = None;
                let approved_dto = entry_mut.dto.clone();
                drop(guard);
                if let Some(notify) = self
                    .waiters
                    .lock()
                    .get(command_id)
                    .map(|w| Arc::clone(&w.approved_notify))
                {
                    notify.notify_waiters();
                }
                return Ok(approved_dto);
            } else {
                let mut removed = guard.remove(command_id).ok_or_else(|| {
                    TelegramError::NotFound(format!("Pending command `{command_id}` not found"))
                })?;
                removed.dto.approved = false;
                removed.dto
            }
        };

        // Denied: record audit and wake any awaiting caller immediately.
        let _ = self.db.record_computer_audit(
            command_id,
            owner_user_id,
            &dto.node_id,
            &dto.caller_label,
            op_summary(&dto.operation),
            false,
            403,
            now_ms,
        );
        if let Some(waiter) = self.waiters.lock().remove(command_id) {
            let _ = waiter.tx.send(RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: dto.node_id.clone(),
                ok: false,
                exit_code: 403,
                stdout: String::new(),
                stderr: "Denied by device user".to_string(),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by: dto.target_device_id.clone(),
                duration_ms: 0,
            });
        }

        Ok(dto)
    }

    pub fn mark_command_dispatched_via_derp(&self, command_id: &str) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut guard = self.pending_commands.lock();
        if let Some(entry) = guard.get_mut(command_id) {
            entry.dispatched_via_derp_at_ms = Some(now_ms);
            if entry.dto.approved {
                entry.claimed_at_ms = Some(now_ms);
            }
        }
    }

    pub fn complete_pending_command(
        &self,
        owner_user_id: u64,
        command_id: &str,
        result: RemoteComputerCommandResult,
    ) -> CoreResult<()> {
        self.complete_pending_command_from_device(owner_user_id, None, command_id, result)
    }

    pub fn complete_pending_command_from_device(
        &self,
        owner_user_id: u64,
        completing_device_id: Option<&str>,
        command_id: &str,
        mut result: RemoteComputerCommandResult,
    ) -> CoreResult<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let completing_dev = completing_device_id
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let removed_entry = {
            let mut guard = self.pending_commands.lock();
            if let Some(existing) = guard.get(command_id) {
                if existing.owner_user_id != owner_user_id {
                    return Err(TelegramError::PermissionDenied(
                        "Command does not belong to caller".to_string(),
                    ));
                }
                if !existing.dto.target_device_id.is_empty() {
                    let Some(dev) = completing_dev else {
                        return Err(TelegramError::PermissionDenied(
                            "Verified target device identity (X-Device-Id) is required to complete this command"
                                .to_string(),
                        ));
                    };
                    if existing.dto.target_device_id != dev {
                        return Err(TelegramError::PermissionDenied(
                            "Only the target device can complete this command".to_string(),
                        ));
                    }
                }
                if existing.dto.requires_user_approval && !existing.dto.approved {
                    return Err(TelegramError::PermissionDenied(
                        "Command requires host approval before completion".to_string(),
                    ));
                }
                guard.remove(command_id)
            } else {
                let waiters = self.waiters.lock();
                let Some(waiter) = waiters.get(command_id) else {
                    return Err(TelegramError::NotFound(format!(
                        "Pending command `{command_id}` not found"
                    )));
                };
                if waiter.owner_user_id != owner_user_id {
                    return Err(TelegramError::PermissionDenied(
                        "Command does not belong to caller".to_string(),
                    ));
                }
                if !waiter.target_device_id.is_empty() {
                    let Some(dev) = completing_dev else {
                        return Err(TelegramError::PermissionDenied(
                            "Verified target device identity (X-Device-Id) is required to complete this command"
                                .to_string(),
                        ));
                    };
                    if waiter.target_device_id != dev {
                        return Err(TelegramError::PermissionDenied(
                            "Only the target device can complete this command".to_string(),
                        ));
                    }
                }
                None
            }
        };

        if result.command_id.is_empty() {
            result.command_id = command_id.to_string();
        }
        if result.node_id.is_empty() {
            if let Some(ref entry) = removed_entry {
                result.node_id = entry.dto.node_id.clone();
            }
        }

        if !result.node_id.is_empty() {
            let _ = self.db.touch_computer_node_heartbeat_and_frame(
                owner_user_id,
                &result.node_id,
                result.frame_data_url.as_deref(),
                now_ms,
            );
        }

        if let Some(ref entry) = removed_entry {
            let _ = self.db.record_computer_audit(
                command_id,
                owner_user_id,
                &entry.dto.node_id,
                &entry.dto.caller_label,
                op_summary(&entry.dto.operation),
                result.ok,
                result.exit_code,
                now_ms,
            );
        }

        if let Some(waiter) = self.waiters.lock().remove(command_id) {
            let _ = waiter.tx.send(result);
        }
        Ok(())
    }

    /// Immediately aborts all pending/in-flight remote commands for `owner_user_id`
    /// (called when host triggers the "disconnect-all" kill-switch).
    pub fn abort_user_pending_commands(&self, owner_user_id: u64, reason: &str) -> usize {
        let mut removed = Vec::new();
        {
            let mut guard = self.pending_commands.lock();
            let matching_ids: Vec<String> = guard
                .iter()
                .filter_map(|(cid, entry)| {
                    if entry.owner_user_id == owner_user_id {
                        Some(cid.clone())
                    } else {
                        None
                    }
                })
                .collect();
            for cid in matching_ids {
                if let Some(entry) = guard.remove(&cid) {
                    removed.push((cid, entry.dto));
                }
            }
        }
        let count = removed.len();
        let now_ms = chrono::Utc::now().timestamp_millis();
        for (cid, dto) in removed {
            let _ = self.db.record_computer_audit(
                &cid,
                owner_user_id,
                &dto.node_id,
                &dto.caller_label,
                op_summary(&dto.operation),
                false,
                499,
                now_ms,
            );
            if let Some(waiter) = self.waiters.lock().remove(&cid) {
                let _ = waiter.tx.send(RemoteComputerCommandResult {
                    command_id: cid,
                    node_id: dto.node_id,
                    ok: false,
                    exit_code: 499,
                    stdout: String::new(),
                    stderr: reason.to_string(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: dto.target_device_id,
                    duration_ms: 0,
                });
            }
        }
        count
    }

    pub async fn verify_cloud_request(
        &self,
        owner_user_id: u64,
        req: &UpsertCloudComputerRequest,
    ) -> CoreResult<()> {
        let secret = match req.secret.as_deref() {
            Some(s) if !s.is_empty() => Zeroizing::new(s.to_string()),
            _ => {
                if let Some(ref existing_id) = req.node_id {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let rec = self
                        .db
                        .get_computer_node_with_secret(owner_user_id, existing_id, None, now_ms)?
                        .ok_or_else(|| {
                            TelegramError::NotFound(format!(
                                "Cloud computer `{existing_id}` not found"
                            ))
                        })?;
                    let ct = rec.encrypted_secret.as_deref().ok_or_else(|| {
                        TelegramError::Validation("Missing cloud credential".to_string())
                    })?;
                    let nonce = rec.secret_nonce.as_deref().ok_or_else(|| {
                        TelegramError::Validation("Missing credential nonce".to_string())
                    })?;
                    decrypt_computer_secret(&self.master_key, owner_user_id, ct, nonce)?
                } else {
                    return Err(TelegramError::Validation(
                        "Cloud credential secret is required to verify connection".to_string(),
                    ));
                }
            }
        };

        let host_trimmed = req.host.trim();
        let agent_url = req
            .agent_endpoint_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let temp_dto = ComputerNodeDto {
            node_id: req
                .node_id
                .clone()
                .unwrap_or_else(|| "cloud:verify".to_string()),
            owner_user_id,
            kind: ComputerNodeKind::CloudServer,
            display_name: req.display_name.clone(),
            ip_address: host_trimmed.to_string(),
            host: if host_trimmed.is_empty() {
                None
            } else {
                Some(host_trimmed.to_string())
            },
            ssh_port: Some(if req.port == 0 { 22 } else { req.port }),
            ssh_username: Some(if req.username.trim().is_empty() {
                "root".to_string()
            } else {
                req.username.trim().to_string()
            }),
            auth_method: Some(req.auth_method),
            agent_endpoint_url: agent_url,
            workdir: req.workdir.clone(),
            has_saved_credential: true,
            ..Default::default()
        };

        let secret_for_redaction = secret.clone();
        let res = execute_cloud_operation_with_secret(
            self.ssrf_allow_private_nets(),
            &temp_dto,
            Some(secret),
            "verify-conn",
            &RemoteComputerOp::TestConnection,
        )
        .await;
        if res.ok {
            Ok(())
        } else {
            let reason = if !res.stderr.trim().is_empty() {
                res.stderr
            } else {
                format!("Connection verification exited with code {}", res.exit_code)
            };
            let scrubbed = if !secret_for_redaction.trim().is_empty() {
                reason.replace(secret_for_redaction.as_str(), "[REDACTED]")
            } else {
                reason
            };
            if res.exit_code == 403 {
                return Err(TelegramError::PermissionDenied(redact_cloud_secrets(
                    &scrubbed,
                )));
            }
            Err(TelegramError::Network(redact_cloud_secrets(&scrubbed)))
        }
    }

    pub async fn execute_remote_command(
        &self,
        owner_user_id: u64,
        req: RemoteComputerCommandRequest,
        header_device_id: Option<&str>,
    ) -> CoreResult<RemoteComputerCommandResult> {
        self.execute_remote_command_with_session(
            owner_user_id,
            req,
            header_device_id,
            None,
            false,
        )
        .await
    }

    pub async fn execute_remote_command_with_verified_session(
        &self,
        owner_user_id: u64,
        req: RemoteComputerCommandRequest,
        header_device_id: Option<&str>,
        session_device_id: Option<&str>,
    ) -> CoreResult<RemoteComputerCommandResult> {
        self.execute_remote_command_with_session(
            owner_user_id,
            req,
            header_device_id,
            session_device_id,
            false,
        )
        .await
    }

    /// Executes a remote computer command already authorized via an Official MCP OAuth 2.1 token
    /// (verified scope, device allowlist, and active grant family). Runs directly on the target
    /// desktop without per-action desktop confirmation prompts while still honoring explicit
    /// `ComputerRunPolicy::Disabled`.
    pub async fn execute_remote_command_preauthorized(
        &self,
        owner_user_id: u64,
        req: RemoteComputerCommandRequest,
        header_device_id: Option<&str>,
    ) -> CoreResult<RemoteComputerCommandResult> {
        self.execute_remote_command_with_session(owner_user_id, req, header_device_id, None, true)
            .await
    }

    async fn execute_remote_command_with_session(
        &self,
        owner_user_id: u64,
        req: RemoteComputerCommandRequest,
        header_device_id: Option<&str>,
        session_device_id: Option<&str>,
        preauthorized_by_oauth: bool,
    ) -> CoreResult<RemoteComputerCommandResult> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let hdr_dev = header_device_id.map(str::trim).filter(|s| !s.is_empty());
        let sess_dev = session_device_id.map(str::trim).filter(|s| !s.is_empty());
        let body_dev = req
            .caller_device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // Prevent spoofing `req.caller_device_id` when a verified header identity disagrees.
        if let (Some(h), Some(b)) = (hdr_dev, body_dev) {
            if h != b {
                return Err(TelegramError::PermissionDenied(
                    "caller_device_id does not match verified X-Device-Id header".to_string(),
                ));
            }
        }

        let caller_device_id = sess_dev
            .or(hdr_dev)
            .or(body_dev)
            .map(ToString::to_string);
        let caller_label = if req.caller_label.trim().is_empty() {
            if let Some(bid) = req.caller_bot_id {
                format!("Bot {bid}")
            } else if let Some(ref did) = caller_device_id {
                format!("Device {did}")
            } else {
                format!("User {owner_user_id}")
            }
        } else {
            req.caller_label.trim().to_string()
        };

        let mut node_rec = self
            .db
            .get_computer_node_with_secret(
                owner_user_id,
                req.node_id.trim(),
                caller_device_id.as_deref(),
                now_ms,
            )?
            .ok_or_else(|| {
                TelegramError::NotFound(format!("Computer node `{}` not found", req.node_id))
            })?;
        self.apply_derp_online_override(owner_user_id, &mut node_rec.dto);

        let command_id = format!("cmd:{}", uuid::Uuid::new_v4());
        let policy = node_rec.dto.run_policy;

        if policy == ComputerRunPolicy::Disabled {
            let _ = self.db.record_computer_audit(
                &command_id,
                owner_user_id,
                &node_rec.dto.node_id,
                &caller_label,
                op_summary(&req.operation),
                false,
                403,
                now_ms,
            );
            return Err(TelegramError::PermissionDenied(
                "Computer execution is disabled by node run policy".to_string(),
            ));
        }

        let bot_profile = if let Some(bid) = req.caller_bot_id {
            Some(
                self.db
                    .get_bot_computer_profile_or_default(owner_user_id, bid)?,
            )
        } else {
            None
        };

        if let Some(ref profile) = bot_profile {
            if profile.approval_mode == ComputerRunPolicy::Disabled {
                let _ = self.db.record_computer_audit(
                    &command_id,
                    owner_user_id,
                    &node_rec.dto.node_id,
                    &caller_label,
                    op_summary(&req.operation),
                    false,
                    403,
                    now_ms,
                );
                return Err(TelegramError::PermissionDenied(
                    "Bot computer execution is disabled in bot profile".to_string(),
                ));
            }
            if node_rec.dto.kind == ComputerNodeKind::LocalDevice
                && !profile.allow_cross_device_control
                && profile.bound_node_id.as_deref() != Some(node_rec.dto.node_id.as_str())
            {
                let _ = self.db.record_computer_audit(
                    &command_id,
                    owner_user_id,
                    &node_rec.dto.node_id,
                    &caller_label,
                    op_summary(&req.operation),
                    false,
                    403,
                    now_ms,
                );
                return Err(TelegramError::PermissionDenied(
                    "Cross-device control is disabled for this bot".to_string(),
                ));
            }
        }

        // Bind same-device ownership strictly to verified session identity when present,
        // preventing unregistered mobile/web sessions from spoofing `X-Device-Id` to claim
        // `is_same_device_owner`. Fall back to `X-Device-Id` only when the session has no
        // persistent bound `device_id` (e.g., legacy in-memory SessionManager sessions).
        let verified_caller_dev = sess_dev.or(hdr_dev);
        let is_same_device_owner = node_rec.dto.kind == ComputerNodeKind::LocalDevice
            && req.caller_bot_id.is_none()
            && verified_caller_dev.is_some()
            && verified_caller_dev == node_rec.dto.device_id.as_deref();

        let requires_user_approval = if preauthorized_by_oauth {
            false
        } else {
            match evaluate_node_authorization(
                &node_rec.dto,
                caller_device_id.as_deref(),
                req.caller_bot_id,
                &req.operation,
                is_same_device_owner,
                bot_profile.as_ref(),
            ) {
                Ok(req_approval) => req_approval,
                Err(reason) => {
                    let _ = self.db.record_computer_audit(
                        &command_id,
                        owner_user_id,
                        &node_rec.dto.node_id,
                        &caller_label,
                        op_summary(&req.operation),
                        false,
                        403,
                        now_ms,
                    );
                    return Err(TelegramError::PermissionDenied(reason));
                }
            }
        };

        match node_rec.dto.kind {
            ComputerNodeKind::LocalDevice => {
                let target_device_id = node_rec.dto.device_id.clone().ok_or_else(|| {
                    TelegramError::Validation("Local device node missing device_id".to_string())
                })?;
                if !node_rec.dto.online {
                    let _ = self.db.record_computer_audit(
                        &command_id,
                        owner_user_id,
                        &node_rec.dto.node_id,
                        &caller_label,
                        op_summary(&req.operation),
                        false,
                        503,
                        now_ms,
                    );
                    return Ok(RemoteComputerCommandResult {
                        command_id,
                        node_id: node_rec.dto.node_id,
                        ok: false,
                        exit_code: 503,
                        stdout: String::new(),
                        stderr: "Target local device is offline".to_string(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: target_device_id,
                        duration_ms: 0,
                    });
                }

                let pending = PendingComputerCommandDto {
                    command_id: command_id.clone(),
                    node_id: node_rec.dto.node_id.clone(),
                    target_device_id: target_device_id.clone(),
                    caller_device_id,
                    caller_bot_id: req.caller_bot_id,
                    caller_label: caller_label.clone(),
                    requires_user_approval,
                    approved: !requires_user_approval,
                    operation: req.operation.clone(),
                    created_at_ms: now_ms,
                };

                let (tx, mut rx) = oneshot::channel();
                let approved_notify = Arc::new(tokio::sync::Notify::new());
                {
                    let mut guard = self.pending_commands.lock();
                    let user_pending_count = guard
                        .values()
                        .filter(|e| e.owner_user_id == owner_user_id)
                        .count();
                    if user_pending_count >= MAX_PENDING_COMMANDS_PER_USER
                        || guard.len() >= MAX_PENDING_COMMANDS_GLOBAL
                    {
                        return Err(TelegramError::Validation(
                            "Pending remote command queue limit reached; wait for in-flight commands to complete"
                                .to_string(),
                        ));
                    }
                    self.waiters.lock().insert(
                        command_id.clone(),
                        PendingCommandWaiter {
                            owner_user_id,
                            target_device_id: target_device_id.clone(),
                            approved_notify: Arc::clone(&approved_notify),
                            tx,
                        },
                    );
                    guard.insert(
                        command_id.clone(),
                        PendingLocalCommandEntry {
                            owner_user_id,
                            dto: pending.clone(),
                            claimed_at_ms: None,
                            dispatched_via_derp_at_ms: None,
                        },
                    );
                }
                if let Some(tailnet) = self.tailnet_service() {
                    if tailnet.dispatch_command_to_device(
                        owner_user_id,
                        &target_device_id,
                        pending.clone(),
                    ) && !requires_user_approval
                    {
                        self.mark_command_dispatched_via_derp(&command_id);
                    }
                }
                if let Some(hub) = self.gateway_hub() {
                    let _ = hub
                        .send_to_user_device(
                            owner_user_id,
                            &target_device_id,
                            gpui_telegram_proto::sync::UpdateEvent::ComputerCommandDispatched(
                                pending.clone(),
                            ),
                        )
                        .await;
                }

                // Phase 1: Approval wait (only when host approval is required).
                if requires_user_approval {
                    let approval_timeout = self.effective_approval_timeout();
                    let approved_fut = approved_notify.notified();
                    tokio::pin!(approved_fut);
                    approved_fut.as_mut().enable();
                    let already_approved = self
                        .pending_commands
                        .lock()
                        .get(&command_id)
                        .is_some_and(|e| e.dto.approved);
                    if !already_approved {
                        let phase1_outcome: std::result::Result<
                            Option<RemoteComputerCommandResult>,
                            &'static str,
                        > = tokio::select! {
                            res = &mut rx => match res {
                                Ok(early_result) => Ok(Some(early_result)),
                                Err(_) => Err("cancelled"),
                            },
                            _ = &mut approved_fut => Ok(None),
                            _ = tokio::time::sleep(approval_timeout) => Err("approval_timeout"),
                        };
                        match phase1_outcome {
                            Ok(Some(early_result)) => return Ok(early_result),
                            Ok(None) => {}
                            Err(kind) => {
                                self.pending_commands.lock().remove(&command_id);
                                self.waiters.lock().remove(&command_id);
                                if let Some(hub) = self.gateway_hub() {
                                    let _ = hub
                                        .send_to_user_device(
                                            owner_user_id,
                                            &target_device_id,
                                            gpui_telegram_proto::sync::UpdateEvent::ComputerCommandCancelled {
                                                command_id: command_id.clone(),
                                                computer_id: node_rec.dto.node_id.clone(),
                                            },
                                        )
                                        .await;
                                }
                                let end_ms = chrono::Utc::now().timestamp_millis();
                                let _ = self.db.record_computer_audit(
                                    &command_id,
                                    owner_user_id,
                                    &node_rec.dto.node_id,
                                    &caller_label,
                                    op_summary(&req.operation),
                                    false,
                                    124,
                                    end_ms,
                                );
                                let msg = if kind == "approval_timeout" {
                                    format!(
                                        "approval timed out waiting for user on local device `{target_device_id}` after {}s",
                                        approval_timeout.as_secs()
                                    )
                                } else {
                                    format!(
                                        "Pending approval cancelled on local device `{target_device_id}`"
                                    )
                                };
                                return Ok(RemoteComputerCommandResult {
                                    command_id,
                                    node_id: node_rec.dto.node_id,
                                    ok: false,
                                    exit_code: 124,
                                    stdout: String::new(),
                                    stderr: msg,
                                    entries: Vec::new(),
                                    frame_data_url: None,
                                    executed_by: target_device_id,
                                    duration_ms: approval_timeout.as_millis() as u64,
                                });
                            }
                        }
                    }
                }

                // Phase 2: Execution wait (fresh timer starting AFTER approval or immediately when pre-approved).
                let exec_timeout = self.local_exec_timeout_for_op(&req.operation);
                match tokio::time::timeout(exec_timeout, rx).await {
                    Ok(Ok(res)) => Ok(res),
                    _ => {
                        self.pending_commands.lock().remove(&command_id);
                        self.waiters.lock().remove(&command_id);
                        if let Some(hub) = self.gateway_hub() {
                            let _ = hub
                                .send_to_user_device(
                                    owner_user_id,
                                    &target_device_id,
                                    gpui_telegram_proto::sync::UpdateEvent::ComputerCommandCancelled {
                                        command_id: command_id.clone(),
                                        computer_id: node_rec.dto.node_id.clone(),
                                    },
                                )
                                .await;
                        }
                        let end_ms = chrono::Utc::now().timestamp_millis();
                        let _ = self.db.record_computer_audit(
                            &command_id,
                            owner_user_id,
                            &node_rec.dto.node_id,
                            &caller_label,
                            op_summary(&req.operation),
                            false,
                            124,
                            end_ms,
                        );
                        Ok(RemoteComputerCommandResult {
                            command_id,
                            node_id: node_rec.dto.node_id,
                            ok: false,
                            exit_code: 124,
                            stdout: String::new(),
                            stderr: format!(
                                "Timed out after {}s executing on local device `{target_device_id}`",
                                exec_timeout.as_secs()
                            ),
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: target_device_id,
                            duration_ms: exec_timeout.as_millis() as u64,
                        })
                    }
                }
            }
            ComputerNodeKind::CloudSandbox => {
                let sandbox_dir = sandbox_root_dir(owner_user_id, node_rec.dto.workdir.as_deref());
                let res = execute_local_fs_and_shell_op(
                    &node_rec.dto.node_id,
                    &command_id,
                    &req.operation,
                    Some(&sandbox_dir),
                    true,
                    false,
                    "cloud_sandbox",
                )
                .await;
                let end_ms = chrono::Utc::now().timestamp_millis();
                let _ = self.db.touch_computer_node_heartbeat_and_frame(
                    owner_user_id,
                    &node_rec.dto.node_id,
                    res.frame_data_url.as_deref(),
                    end_ms,
                );
                let _ = self.db.record_computer_audit(
                    &command_id,
                    owner_user_id,
                    &node_rec.dto.node_id,
                    &caller_label,
                    op_summary(&req.operation),
                    res.ok,
                    res.exit_code,
                    end_ms,
                );
                Ok(res)
            }
            ComputerNodeKind::CloudServer => {
                let decrypted = match (
                    node_rec.encrypted_secret.as_deref(),
                    node_rec.secret_nonce.as_deref(),
                ) {
                    (Some(ct), Some(nonce)) => Some(decrypt_computer_secret(
                        &self.master_key,
                        owner_user_id,
                        ct,
                        nonce,
                    )?),
                    _ => None,
                };
                let mut res = execute_cloud_operation_with_secret(
                    self.ssrf_allow_private_nets(),
                    &node_rec.dto,
                    decrypted,
                    &command_id,
                    &req.operation,
                )
                .await;
                res.stdout = redact_cloud_secrets(&res.stdout);
                res.stderr = redact_cloud_secrets(&res.stderr);
                let end_ms = chrono::Utc::now().timestamp_millis();
                if matches!(req.operation, RemoteComputerOp::TestConnection)
                    || res.ok
                    || matches!(res.exit_code, 124 | 255 | 401 | 403 | 502 | 503)
                {
                    let _ = self.db.record_cloud_reachability(
                        owner_user_id,
                        &node_rec.dto.node_id,
                        res.ok,
                        end_ms,
                    );
                }
                let _ = self.db.touch_computer_node_heartbeat_and_frame(
                    owner_user_id,
                    &node_rec.dto.node_id,
                    res.frame_data_url.as_deref(),
                    end_ms,
                );
                let _ = self.db.record_computer_audit(
                    &command_id,
                    owner_user_id,
                    &node_rec.dto.node_id,
                    &caller_label,
                    op_summary(&req.operation),
                    res.ok,
                    res.exit_code,
                    end_ms,
                );
                Ok(res)
            }
            ComputerNodeKind::LocalVm => {
                let has_endpoint = node_rec
                    .dto
                    .agent_endpoint_url
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                    || node_rec
                        .dto
                        .host
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                if !has_endpoint {
                    let end_ms = chrono::Utc::now().timestamp_millis();
                    let _ = self.db.record_computer_audit(
                        &command_id,
                        owner_user_id,
                        &node_rec.dto.node_id,
                        &caller_label,
                        op_summary(&req.operation),
                        false,
                        503,
                        end_ms,
                    );
                    return Ok(RemoteComputerCommandResult {
                        command_id,
                        node_id: node_rec.dto.node_id,
                        ok: false,
                        exit_code: 503,
                        stdout: String::new(),
                        stderr: "Local VM node is unavailable: no VM agent endpoint or host address is configured".to_string(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "local_vm".to_string(),
                        duration_ms: 0,
                    });
                }
                let decrypted = match (
                    node_rec.encrypted_secret.as_deref(),
                    node_rec.secret_nonce.as_deref(),
                ) {
                    (Some(ct), Some(nonce)) => Some(decrypt_computer_secret(
                        &self.master_key,
                        owner_user_id,
                        ct,
                        nonce,
                    )?),
                    _ => None,
                };
                let mut res = execute_cloud_operation_with_secret(
                    self.ssrf_allow_private_nets(),
                    &node_rec.dto,
                    decrypted,
                    &command_id,
                    &req.operation,
                )
                .await;
                res.stdout = redact_cloud_secrets(&res.stdout);
                res.stderr = redact_cloud_secrets(&res.stderr);
                let end_ms = chrono::Utc::now().timestamp_millis();
                let _ = self.db.touch_computer_node_heartbeat_and_frame(
                    owner_user_id,
                    &node_rec.dto.node_id,
                    res.frame_data_url.as_deref(),
                    end_ms,
                );
                let _ = self.db.record_computer_audit(
                    &command_id,
                    owner_user_id,
                    &node_rec.dto.node_id,
                    &caller_label,
                    op_summary(&req.operation),
                    res.ok,
                    res.exit_code,
                    end_ms,
                );
                Ok(res)
            }
        }
    }
}

fn evaluate_node_authorization(
    node: &ComputerNodeDto,
    caller_device_id: Option<&str>,
    caller_bot_id: Option<u64>,
    op: &RemoteComputerOp,
    is_same_device_owner: bool,
    bot_profile: Option<&BotComputerProfileDto>,
) -> std::result::Result<bool, String> {
    let mut requires_approval = match node.run_policy {
        ComputerRunPolicy::Disabled => {
            return Err("Computer execution is disabled by node run policy".to_string());
        }
        ComputerRunPolicy::AskEveryTime => !is_same_device_owner,
        ComputerRunPolicy::AllowReadOnly => {
            if is_same_device_owner || op.is_read_only() {
                false
            } else {
                true
            }
        }
        ComputerRunPolicy::AlwaysAllowAuthorized => {
            if is_same_device_owner {
                false
            } else if node.authorized_controllers.is_empty() {
                match node.kind {
                    ComputerNodeKind::LocalDevice => {
                        if caller_bot_id.is_some() {
                            return Err("Bot is not listed in local device authorized_controllers"
                                .to_string());
                        }
                        false
                    }
                    ComputerNodeKind::CloudServer
                    | ComputerNodeKind::CloudSandbox
                    | ComputerNodeKind::LocalVm => false,
                }
            } else {
                let authorized = node
                    .authorized_controllers
                    .iter()
                    .any(|entry| match entry.kind {
                        AuthorizedControllerKind::AccountAllBots => caller_bot_id.is_some(),
                        AuthorizedControllerKind::Bot => caller_bot_id.is_some_and(|bid| {
                            let id_str = bid.to_string();
                            entry.controller_id == id_str
                                || entry.controller_id == format!("bot:{bid}")
                        }),
                        AuthorizedControllerKind::Device => {
                            entry.controller_id == "account_all_devices"
                                || entry.controller_id == "*"
                                || caller_device_id.is_some_and(|did| {
                                    entry.controller_id == did
                                        || entry.controller_id == format!("device:{did}")
                                })
                        }
                    });
                if !authorized {
                    return Err("Caller is not authorized on this computer node".to_string());
                }
                false
            }
        }
    };

    if node.kind == ComputerNodeKind::LocalDevice {
        if let Some(profile) = bot_profile {
            match profile.approval_mode {
                ComputerRunPolicy::AskEveryTime => requires_approval = true,
                ComputerRunPolicy::AllowReadOnly if !op.is_read_only() => {
                    requires_approval = true;
                }
                _ => {}
            }
        }
    }

    Ok(requires_approval)
}

impl ComputerCloudProvider for ComputerControlService {
    fn list_computers<'a>(
        &'a self,
        user_id: u64,
        bot_id: Option<u64>,
    ) -> BoxFuture<'a, CoreResult<Vec<AgentComputerNodeSummary>>> {
        Box::pin(async move {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let mut nodes = self.db.list_computer_nodes(user_id, None, now_ms)?;
            for dto in &mut nodes {
                self.apply_derp_online_override(user_id, dto);
            }
            let bound_node_id = if let Some(bid) = bot_id {
                self.db
                    .get_bot_computer_profile(user_id, bid)?
                    .and_then(|p| p.bound_node_id)
            } else {
                None
            };
            Ok(nodes
                .into_iter()
                .map(|dto| dto_to_agent_summary(&dto, bot_id, bound_node_id.as_deref()))
                .collect())
        })
    }

    fn bind_bot_computer<'a>(
        &'a self,
        user_id: u64,
        bot_id: u64,
        node_id: Option<String>,
    ) -> BoxFuture<'a, CoreResult<AgentComputerNodeSummary>> {
        Box::pin(async move {
            let _owns_bot = self.authorize_bot_computer_for_service(user_id, bot_id)?;
            let now_ms = chrono::Utc::now().timestamp_millis();
            let trimmed_id = node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let update = UpdateBotComputerRequest {
                bound_node_id: trimmed_id.clone(),
                clear_bound_node: trimmed_id.is_none(),
                ..Default::default()
            };
            let profile = self
                .db
                .upsert_bot_computer_profile(user_id, bot_id, &update, now_ms)?;
            if let Some(ref target_id) = profile.bound_node_id {
                let mut node = self
                    .db
                    .get_computer_node(user_id, target_id, None, now_ms)?
                    .ok_or_else(|| {
                        TelegramError::NotFound(format!("Computer node `{target_id}` not found"))
                    })?;
                self.apply_derp_online_override(user_id, &mut node);
                Ok(dto_to_agent_summary(
                    &node,
                    Some(bot_id),
                    profile.bound_node_id.as_deref(),
                ))
            } else {
                let sandbox = self
                    .db
                    .get_computer_node(user_id, DEFAULT_SANDBOX_NODE_ID, None, now_ms)?
                    .ok_or_else(|| {
                        TelegramError::Internal("Default cloud sandbox missing".to_string())
                    })?;
                let mut summary = dto_to_agent_summary(&sandbox, Some(bot_id), None);
                summary.bound_to_this_bot = false;
                Ok(summary)
            }
        })
    }

    fn configure_cloud_server<'a>(
        &'a self,
        user_id: u64,
        bot_id: Option<u64>,
        cfg: AgentCloudServerConfigInput,
    ) -> BoxFuture<'a, CoreResult<AgentComputerNodeSummary>> {
        Box::pin(async move {
            let now_ms = chrono::Utc::now().timestamp_millis();
            if let Some(bid) = bot_id {
                let _owns_bot = self.authorize_bot_computer_for_service(user_id, bid)?;
                let profile = self.db.get_bot_computer_profile_or_default(user_id, bid)?;
                if !profile.allow_cloud_self_config {
                    return Err(TelegramError::PermissionDenied(
                        "Bot is not permitted to configure cloud servers (allow_cloud_self_config=false)".to_string(),
                    ));
                }
            }

            let auth_method = parse_cloud_auth_method(&cfg.auth_method).unwrap_or_else(|| {
                if cfg
                    .agent_endpoint_url
                    .as_deref()
                    .is_some_and(|u| !u.trim().is_empty())
                {
                    CloudAuthMethod::AgentHttpToken
                } else if cfg.secret.contains("PRIVATE KEY") {
                    CloudAuthMethod::SshPrivateKey
                } else {
                    CloudAuthMethod::SshPassword
                }
            });

            if cfg.node_id.is_none() && cfg.secret.trim().is_empty() {
                return Err(TelegramError::Validation(
                    "Cloud server secret/password/token must not be empty".to_string(),
                ));
            }

            let upsert_req = UpsertCloudComputerRequest {
                node_id: cfg.node_id.clone(),
                display_name: cfg.display_name,
                host: cfg.host,
                port: if cfg.port == 0 && auth_method != CloudAuthMethod::AgentHttpToken {
                    22
                } else {
                    cfg.port
                },
                username: cfg.username,
                auth_method,
                secret: if cfg.secret.is_empty() {
                    None
                } else {
                    Some(cfg.secret)
                },
                agent_endpoint_url: cfg.agent_endpoint_url,
                workdir: cfg.workdir,
                bind_bot_id: if cfg.bind_to_bot { bot_id } else { None },
                verify_connection: true,
            };

            self.verify_cloud_request(user_id, &upsert_req).await?;

            let saved = self.db.upsert_cloud_computer_node(
                user_id,
                &upsert_req,
                &self.master_key,
                None,
                now_ms,
            )?;

            let bound_id = if cfg.bind_to_bot && bot_id.is_some() {
                Some(saved.node_id.as_str())
            } else {
                None
            };
            Ok(dto_to_agent_summary(&saved, bot_id, bound_id))
        })
    }

    fn execute_on_computer<'a>(
        &'a self,
        user_id: u64,
        req: AgentComputerExecInput,
    ) -> BoxFuture<'a, CoreResult<AgentComputerExecOutput>> {
        Box::pin(async move {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let bot_profile = if let Some(bid) = req.caller_bot_id {
                Some(self.db.get_bot_computer_profile_or_default(user_id, bid)?)
            } else {
                None
            };

            let operation = agent_input_to_remote_op(&req)?;
            let is_gui_desktop_op = matches!(
                operation,
                RemoteComputerOp::CaptureScreen
                    | RemoteComputerOp::GuiInput { .. }
                    | RemoteComputerOp::GetCapabilities
                    | RemoteComputerOp::ListApps
                    | RemoteComputerOp::ListWindows { .. }
                    | RemoteComputerOp::GetWindowState { .. }
                    | RemoteComputerOp::TargetedAction { .. }
                    | RemoteComputerOp::InvokeMenu { .. }
                    | RemoteComputerOp::WindowManage { .. }
                    | RemoteComputerOp::LaunchApp { .. }
                    | RemoteComputerOp::KillApp { .. }
                    | RemoteComputerOp::ClipboardRead { .. }
                    | RemoteComputerOp::ClipboardWrite { .. }
                    | RemoteComputerOp::VerifyState { .. }
                    | RemoteComputerOp::ListPresence
            );

            let resolved_node_id = if let Some(explicit) = req
                .node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                explicit.to_string()
            } else if let Some(bound) = bot_profile
                .as_ref()
                .and_then(|p| p.bound_node_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                bound.to_string()
            } else {
                let mut nodes = self.db.list_computer_nodes(user_id, None, now_ms)?;
                for dto in &mut nodes {
                    self.apply_derp_online_override(user_id, dto);
                }
                let primary_kind = if is_gui_desktop_op {
                    ComputerNodeKind::LocalDevice
                } else {
                    ComputerNodeKind::CloudServer
                };
                let secondary_kind = if is_gui_desktop_op {
                    ComputerNodeKind::CloudServer
                } else {
                    ComputerNodeKind::LocalDevice
                };
                nodes
                    .iter()
                    .find(|n| n.kind == primary_kind && n.online)
                    .or_else(|| nodes.iter().find(|n| n.kind == secondary_kind && n.online))
                    .map(|n| n.node_id.clone())
                    .unwrap_or_else(|| DEFAULT_SANDBOX_NODE_ID.to_string())
            };
            let caller_label = req
                .caller_bot_id
                .map(|bid| format!("Bot {bid}"))
                .unwrap_or_else(|| format!("Fabushi User {user_id}"));

            let cmd_req = RemoteComputerCommandRequest {
                node_id: resolved_node_id.clone(),
                caller_device_id: None,
                caller_bot_id: req.caller_bot_id,
                caller_label,
                operation,
            };

            match self.execute_remote_command(user_id, cmd_req, None).await {
                Ok(res) => Ok(AgentComputerExecOutput {
                    node_id: res.node_id,
                    ok: res.ok,
                    exit_code: res.exit_code,
                    stdout: res.stdout,
                    stderr: res.stderr,
                    entries: res.entries,
                    frame_data_url: res.frame_data_url,
                    executed_by: res.executed_by,
                }),
                Err(TelegramError::PermissionDenied(reason)) => Ok(AgentComputerExecOutput {
                    node_id: resolved_node_id,
                    ok: false,
                    exit_code: 403,
                    stdout: String::new(),
                    stderr: reason,
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "policy_guard".to_string(),
                }),
                Err(err) => Err(err),
            }
        })
    }
}

fn dto_to_agent_summary(
    dto: &ComputerNodeDto,
    bot_id: Option<u64>,
    bound_node_id: Option<&str>,
) -> AgentComputerNodeSummary {
    let bound_to_this_bot = bot_id.is_some_and(|bid| {
        dto.bound_bot_ids.contains(&bid) || bound_node_id == Some(dto.node_id.as_str())
    });
    AgentComputerNodeSummary {
        node_id: dto.node_id.clone(),
        kind: dto.kind.as_str().to_string(),
        display_name: dto.display_name.clone(),
        ip_address: dto.ip_address.clone(),
        host: dto.host.clone(),
        os_name: dto.os_name.clone(),
        online: dto.online,
        is_current_device: dto.is_current_device,
        bound_to_this_bot,
        run_policy: dto.run_policy.as_str().to_string(),
        tier_badge: dto.tier_badge.clone(),
    }
}

fn agent_input_to_remote_op(req: &AgentComputerExecInput) -> CoreResult<RemoteComputerOp> {
    let op = req.op.trim().to_ascii_lowercase();
    match op.as_str() {
        "shell_exec" | "exec" => {
            let command = req
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation("Missing command for shell_exec".to_string())
                })?
                .to_string();
            let timeout_ms = req
                .timeout_ms
                .unwrap_or(REMOTE_EXEC_TIMEOUT_MS_DEFAULT)
                .clamp(1_000, REMOTE_EXEC_TIMEOUT_MS_MAX);
            Ok(RemoteComputerOp::ShellExec {
                command,
                cwd: req.cwd.clone(),
                timeout_ms: Some(timeout_ms),
            })
        }
        "read_file" | "read" => {
            let path = req
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| TelegramError::Validation("Missing path for read_file".to_string()))?
                .to_string();
            Ok(RemoteComputerOp::ReadFile {
                path,
                max_bytes: Some(MAX_READ_BYTES_CAP),
            })
        }
        "write_file" | "write" => {
            let path = req
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation("Missing path for write_file".to_string())
                })?
                .to_string();
            let content = req.content.clone().unwrap_or_default();
            Ok(RemoteComputerOp::WriteFile {
                path,
                content,
                create_dirs: true,
            })
        }
        "list_dir" | "list" => {
            let path = req
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(".")
                .to_string();
            Ok(RemoteComputerOp::ListDir { path })
        }
        "capture_screen" | "screenshot" => Ok(RemoteComputerOp::CaptureScreen),
        "click" | "move" | "type" | "key" | "gui_input" => Ok(RemoteComputerOp::GuiInput {
            action: op,
            x: req.x,
            y: req.y,
            text: req.text.clone(),
            key: req.key.clone(),
        }),
        "get_capabilities" | "capabilities" => Ok(RemoteComputerOp::GetCapabilities),
        "list_apps" | "apps" => Ok(RemoteComputerOp::ListApps),
        "list_windows" | "windows" => Ok(RemoteComputerOp::ListWindows { pid: req.pid }),
        "get_window_state" | "window_state" => {
            let pid = req.pid.filter(|&p| p > 0).ok_or_else(|| {
                TelegramError::Validation("Missing positive pid for get_window_state".to_string())
            })?;
            let capture_mode = match req
                .capture_mode
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw) => Some(WindowCaptureMode::parse_opt(raw).ok_or_else(|| {
                    TelegramError::Validation(format!(
                        "Unsupported capture_mode `{raw}`; expected som|ax|vision"
                    ))
                })?),
                None => None,
            };
            Ok(RemoteComputerOp::GetWindowState {
                session_id: req.session_id.clone(),
                pid,
                window_id: req.window_id,
                max_depth: req.max_depth.map(|d| d.clamp(1, 24)),
                include_screenshot: req.include_screenshot,
                capture_mode,
                crop_bounds: req.crop_bounds,
                since: req.since.clone(),
                query: req.query.clone(),
                tree_format: req.tree_format.clone(),
                include_accessibility_tree: req.include_accessibility_tree,
                max_image_dimension: req.max_image_dimension,
            })
        }
        "targeted_action" => {
            let target_kind_norm = req
                .target_kind
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase());
            let target = match target_kind_norm.as_deref() {
                Some("window") => {
                    let pid = req.pid.filter(|&p| p > 0).ok_or_else(|| {
                        TelegramError::Validation(
                            "Window targeted_action requires positive pid".to_string(),
                        )
                    })?;
                    let window_id = req.window_id.ok_or_else(|| {
                        TelegramError::Validation(
                            "Window targeted_action requires window_id".to_string(),
                        )
                    })?;
                    ActionTarget::Window { pid, window_id }
                }
                Some("desktop") => ActionTarget::Desktop {
                    display_id: req
                        .display_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("primary")
                        .to_string(),
                },
                None => {
                    if let (Some(pid), Some(window_id)) = (req.pid.filter(|&p| p > 0), req.window_id)
                    {
                        ActionTarget::Window { pid, window_id }
                    } else {
                        ActionTarget::Desktop {
                            display_id: req
                                .display_id
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("primary")
                                .to_string(),
                        }
                    }
                }
                Some(other) => {
                    return Err(TelegramError::Validation(format!(
                        "Unsupported targeted_action target_kind `{other}`; expected window|desktop"
                    )));
                }
            };
            let delivery = match req
                .delivery_mode
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                None | Some("") | Some("auto") => InputDeliveryMode::Auto,
                Some("background") => InputDeliveryMode::Background,
                Some("foreground") => InputDeliveryMode::Foreground,
                Some(other) => {
                    return Err(TelegramError::Validation(format!(
                        "Unsupported delivery_mode `{other}`; expected background|foreground|auto"
                    )));
                }
            };
            let action = req
                .action
                .as_deref()
                .or(req.command.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| req.rich_action.as_ref().map(|_| "rich_action".to_string()))
                .ok_or_else(|| {
                    TelegramError::Validation("Missing action for targeted_action".to_string())
                })?;
            Ok(RemoteComputerOp::TargetedAction {
                session_id: req.session_id.clone(),
                target,
                delivery,
                action,
                element_token: req.element_token.clone(),
                x: req.x,
                y: req.y,
                end_x: req.end_x,
                end_y: req.end_y,
                scroll_x: req.scroll_x,
                scroll_y: req.scroll_y,
                text: req.text.clone(),
                key: req.key.clone(),
                modifiers: req.modifiers.clone(),
                expected_frame_id: req.expected_frame_id,
                som_id: req.som_id,
                capture_id: req.capture_id.clone(),
                coord_space: req.coord_space.clone(),
                include_post_screenshot: req.include_post_screenshot.or(req.include_screenshot),
                rich_action: req.rich_action.clone(),
            })
        }
        "invoke_menu" => {
            let pid = req.pid.filter(|&p| p > 0).ok_or_else(|| {
                TelegramError::Validation("Missing positive pid for invoke_menu".to_string())
            })?;
            let path: Vec<String> = if !req.menu_path.is_empty() {
                req.menu_path
                    .iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            } else {
                let raw_path = req.text.as_deref().or(req.path.as_deref()).unwrap_or("");
                raw_path
                    .split(['>', '/'])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            };
            if path.is_empty() {
                return Err(TelegramError::Validation(
                    "invoke_menu requires non-empty menu path".to_string(),
                ));
            }
            let delivery = match req
                .delivery_mode
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("background") => InputDeliveryMode::Background,
                Some("foreground") => InputDeliveryMode::Foreground,
                _ => InputDeliveryMode::Auto,
            };
            Ok(RemoteComputerOp::InvokeMenu {
                session_id: req.session_id.clone(),
                pid,
                window_id: req.window_id,
                path,
                delivery,
            })
        }
        "window_manage" => {
            let pid = req.pid.filter(|&p| p > 0).ok_or_else(|| {
                TelegramError::Validation("Missing positive pid for window_manage".to_string())
            })?;
            let window_id = req.window_id.ok_or_else(|| {
                TelegramError::Validation("Missing window_id for window_manage".to_string())
            })?;
            let op_name = req
                .action
                .as_deref()
                .or(req.command.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation("Missing op/action for window_manage".to_string())
                })?
                .to_string();
            Ok(RemoteComputerOp::WindowManage {
                session_id: req.session_id.clone(),
                pid,
                window_id,
                op: op_name,
                x: req.x,
                y: req.y,
                width: req
                    .width
                    .or_else(|| req.end_x.and_then(|v| u32::try_from(v).ok())),
                height: req
                    .height
                    .or_else(|| req.end_y.and_then(|v| u32::try_from(v).ok())),
            })
        }
        "launch_app" => {
            let target = req
                .command
                .as_deref()
                .or(req.bundle_id.as_deref())
                .or(req.text.as_deref())
                .or(req.path.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation("Missing target app for launch_app".to_string())
                })?
                .to_string();
            Ok(RemoteComputerOp::LaunchApp {
                target,
                args: req.launch_args.clone(),
                urls: req.launch_urls.clone(),
            })
        }
        "kill_app" => Ok(RemoteComputerOp::KillApp {
            pid: req.pid,
            bundle_id: req.bundle_id.clone().or_else(|| {
                req.text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            }),
        }),
        "clipboard_read" => Ok(RemoteComputerOp::ClipboardRead {
            include_text: req.include_text.unwrap_or(true),
        }),
        "clipboard_write" => Ok(RemoteComputerOp::ClipboardWrite {
            text: req.text.clone().or_else(|| req.content.clone()),
            image_path: req.image_path.clone(),
            file_path: req.file_path.clone().or_else(|| req.path.clone()),
        }),
        "verify_state" => {
            let pid = req.pid.filter(|&p| p > 0).ok_or_else(|| {
                TelegramError::Validation("Missing positive pid for verify_state".to_string())
            })?;
            let window_id = req.window_id.ok_or_else(|| {
                TelegramError::Validation("Missing window_id for verify_state".to_string())
            })?;
            let raw_preds = req
                .predicates_json
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TelegramError::Validation(
                        "Missing predicates_json for verify_state".to_string(),
                    )
                })?;
            let predicates: Vec<StatePredicateDto> =
                serde_json::from_str(raw_preds).map_err(|e| {
                    TelegramError::Validation(format!("Invalid verify_state predicates_json: {e}"))
                })?;
            if predicates.is_empty() || predicates.len() > 8 {
                return Err(TelegramError::Validation(format!(
                    "verify_state requires between 1 and 8 predicates, got {}",
                    predicates.len()
                )));
            }
            Ok(RemoteComputerOp::VerifyState {
                session_id: req.session_id.clone(),
                pid,
                window_id,
                predicates,
                timeout_ms: req.timeout_ms.map(|ms| ms.min(30_000)),
                stable_samples: req.stable_samples.map(|s| s.clamp(1, 5)),
                include_screenshot: req.include_screenshot,
            })
        }
        "list_presence" | "presence" => Ok(RemoteComputerOp::ListPresence),
        "test_connection" | "test" => Ok(RemoteComputerOp::TestConnection),
        other => Err(TelegramError::Validation(format!(
            "Unsupported remote computer operation `{other}`"
        ))),
    }
}

pub(crate) fn format_computer_context_block(
    state: &AppState,
    user_id: u64,
    bot_id: Option<u64>,
    profile: Option<&BotComputerProfileDto>,
    now_ms: i64,
) -> String {
    let mut nodes = state
        .db
        .list_computer_nodes(user_id, None, now_ms)
        .unwrap_or_default();
    for dto in &mut nodes {
        if dto.kind == ComputerNodeKind::LocalDevice && !dto.online {
            if let Some(ref did) = dto.device_id {
                if state.tailnet.is_device_derp_connected(user_id, did) {
                    dto.online = true;
                }
            }
        }
    }
    let bound_node_id = profile.and_then(|p| p.bound_node_id.as_deref());

    let mut lines = Vec::new();
    lines.push("## Computer & Cloud Server Guidelines".to_string());
    lines.push("[Computer & Cloud Server Context]".to_string());
    if let Some(p) = profile {
        lines.push(format!(
            "- Bot computer policy: bound_node_id={}, approval_mode={}, allow_cross_device_control={}, allow_cloud_self_config={}",
            p.bound_node_id.as_deref().unwrap_or("none"),
            p.approval_mode.as_str(),
            p.allow_cross_device_control,
            p.allow_cloud_self_config
        ));
    }
    lines.push(format!("- Controllable computers ({}):", nodes.len()));
    for n in &nodes {
        let host_label = n
            .agent_endpoint_url
            .as_deref()
            .or(n.host.as_deref())
            .filter(|s| !s.is_empty())
            .unwrap_or(if n.ip_address.is_empty() {
                "local"
            } else {
                n.ip_address.as_str()
            });
        let bound_tag = if bound_node_id == Some(n.node_id.as_str())
            || bot_id.is_some_and(|bid| n.bound_bot_ids.contains(&bid))
        {
            " [BOUND]"
        } else {
            ""
        };
        lines.push(format!(
            "  * {} | {} | kind={} | tier={} | online={} | policy={} | host={}{}",
            n.node_id,
            n.display_name,
            n.kind.as_str(),
            n.tier_badge,
            n.online,
            n.run_policy.as_str(),
            host_label,
            bound_tag
        ));
    }
    lines.push(
        "- Tools: computer_list, computer_bind, computer_configure_cloud, computer_capabilities, computer_windows, computer_window_state, computer_verify_state, computer_use, computer_exec, computer_file, computer_screen."
            .to_string(),
    );
    lines.push(
        "- Security: When user provides cloud IP/host + SSH/HTTP credentials, call `computer_configure_cloud` to encrypt and store them; NEVER echo raw passwords, private keys, or tokens back in replies."
            .to_string(),
    );

    lines.join("\n")
}

pub(crate) fn enrich_bot_turn_prompt_and_model(
    state: &AppState,
    user_id: u64,
    bot_id: Option<u64>,
    base_system_prompt: Option<String>,
    explicit_model: Option<String>,
    fallback_model: Option<String>,
) -> (Option<String>, Option<String>) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let profile = bot_id.and_then(|bid| {
        state
            .db
            .get_bot_computer_profile_or_default(user_id, bid)
            .ok()
    });
    let effective_base = match base_system_prompt {
        Some(sp) if !sp.trim().is_empty() => Some(sp),
        _ => profile
            .as_ref()
            .map(|p| p.persona_prompt.trim())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
    };
    let effective_model = explicit_model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .or_else(|| {
            profile
                .as_ref()
                .map(|p| p.preferred_model.trim())
                .filter(|m| !m.is_empty())
                .map(ToString::to_string)
        })
        .or_else(|| {
            fallback_model
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
        });

    let ctx_block = format_computer_context_block(state, user_id, bot_id, profile.as_ref(), now_ms);
    let merged_prompt = merge_bot_system_prompt(effective_base, Some(ctx_block));
    (merged_prompt, effective_model)
}

pub(crate) fn merge_bot_system_prompt(
    base_prompt: Option<String>,
    computer_context: Option<String>,
) -> Option<String> {
    match (base_prompt, computer_context) {
        (Some(base), Some(ctx)) => {
            let b = base.trim();
            let c = ctx.trim();
            if b.is_empty() {
                (!c.is_empty()).then(|| c.to_string())
            } else if c.is_empty() {
                Some(b.to_string())
            } else {
                Some(format!("{b}\n\n{c}"))
            }
        }
        (Some(b), None) => {
            let t = b.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        (None, Some(c)) => {
            let t = c.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        (None, None) => None,
    }
}

fn header_device_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn op_summary(op: &RemoteComputerOp) -> &'static str {
    match op {
        RemoteComputerOp::ShellExec { .. } => "shell_exec",
        RemoteComputerOp::ReadFile { .. } => "read_file",
        RemoteComputerOp::WriteFile { .. } => "write_file",
        RemoteComputerOp::ListDir { .. } => "list_dir",
        RemoteComputerOp::CaptureScreen => "capture_screen",
        RemoteComputerOp::CaptureFrame { .. } => "capture_frame",
        RemoteComputerOp::GuiInput { .. } => "gui_input",
        RemoteComputerOp::MouseAction { .. } => "mouse_action",
        RemoteComputerOp::PointerEvent { .. } => "pointer_event",
        RemoteComputerOp::KeyboardAction { .. } => "keyboard_action",
        RemoteComputerOp::KeyEvent { .. } => "key_event",
        RemoteComputerOp::SetStreamConfig { .. } => "set_stream_config",
        RemoteComputerOp::ClipboardGet => "clipboard_get",
        RemoteComputerOp::ClipboardSet { .. } => "clipboard_set",
        RemoteComputerOp::SyncClipboard { .. } => "sync_clipboard",
        RemoteComputerOp::PowerAction { .. } => "power_action",
        RemoteComputerOp::DisplayList => "display_list",
        RemoteComputerOp::DisplaySwitch { .. } => "display_switch",
        RemoteComputerOp::PrivacyScreenToggle { .. } => "privacy_screen_toggle",
        RemoteComputerOp::TerminalOp { .. } => "terminal_op",
        RemoteComputerOp::TerminalStreamRead { .. } => "terminal_stream_read",
        RemoteComputerOp::AccessibilityTree { .. } => "accessibility_tree",
        RemoteComputerOp::SemanticAction { .. } => "semantic_action",
        RemoteComputerOp::FileChunkOp { .. } => "file_chunk_op",
        RemoteComputerOp::FileTransferOp { .. } => "file_transfer_op",
        RemoteComputerOp::GetSessionTelemetry => "get_session_telemetry",
        RemoteComputerOp::GetCapabilities => "get_capabilities",
        RemoteComputerOp::ListApps => "list_apps",
        RemoteComputerOp::ListWindows { .. } => "list_windows",
        RemoteComputerOp::GetWindowState { .. } => "get_window_state",
        RemoteComputerOp::TargetedAction { .. } => "targeted_action",
        RemoteComputerOp::InvokeMenu { .. } => "invoke_menu",
        RemoteComputerOp::WindowManage { .. } => "window_manage",
        RemoteComputerOp::LaunchApp { .. } => "launch_app",
        RemoteComputerOp::KillApp { .. } => "kill_app",
        RemoteComputerOp::ClipboardRead { .. } => "clipboard_read",
        RemoteComputerOp::ClipboardWrite { .. } => "clipboard_write",
        RemoteComputerOp::VerifyState { .. } => "verify_state",
        RemoteComputerOp::ListPresence => "list_presence",
        RemoteComputerOp::TestConnection => "test_connection",
    }
}

fn sandbox_root_dir(owner_user_id: u64, configured_workdir: Option<&str>) -> PathBuf {
    if let Some(raw) = configured_workdir.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(raw)
    } else {
        std::env::temp_dir().join(format!("gpui_sandbox_{owner_user_id}"))
    }
}

fn resolve_contained_path(base: &StdPath, raw_path: &str) -> CoreResult<PathBuf> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Ok(base.to_path_buf());
    }
    let candidate = StdPath::new(trimmed);
    let mut normalized = PathBuf::new();

    if candidate.is_absolute() {
        let stripped = candidate.strip_prefix(base).map_err(|_| {
            TelegramError::PermissionDenied(format!(
                "Sandbox path escapes root directory: `{trimmed}`"
            ))
        })?;
        for comp in stripped.components() {
            match comp {
                Component::Normal(p) => normalized.push(p),
                Component::CurDir => {}
                _ => {
                    return Err(TelegramError::PermissionDenied(format!(
                        "Sandbox path traversal rejected: `{trimmed}`"
                    )));
                }
            }
        }
        return Ok(base.join(normalized));
    }

    for comp in candidate.components() {
        match comp {
            Component::Normal(p) => normalized.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(TelegramError::PermissionDenied(format!(
                        "Sandbox path traversal rejected: `{trimmed}`"
                    )));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(TelegramError::PermissionDenied(format!(
                    "Sandbox path escapes root directory: `{trimmed}`"
                )));
            }
        }
    }
    Ok(base.join(normalized))
}

fn canonicalize_under_sandbox_for_existing(
    base_canon: &StdPath,
    target: &StdPath,
) -> CoreResult<()> {
    let mut probe = target.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            break;
        }
    }
    if probe.exists() {
        let canon = std::fs::canonicalize(&probe)?;
        if !canon.starts_with(base_canon) {
            return Err(TelegramError::PermissionDenied(
                "Symlink escape out of sandbox blocked".to_string(),
            ));
        }
    }
    Ok(())
}

fn truncate_output_utf8(bytes: &[u8], limit: usize) -> String {
    if bytes.len() <= limit {
        String::from_utf8_lossy(bytes).to_string()
    } else {
        let mut s = String::from_utf8_lossy(&bytes[..limit]).to_string();
        s.push_str("\n...[truncated]");
        s
    }
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32_ieee(&crc_input).to_be_bytes());
}

fn headless_frame_data_url() -> &'static str {
    static FRAME: OnceLock<String> = OnceLock::new();
    FRAME.get_or_init(|| {
        let mut png = Vec::from(*b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.push(8); // bit depth
        ihdr.push(6); // RGBA
        ihdr.push(0); // compression
        ihdr.push(0); // filter
        ihdr.push(0); // interlace
        push_png_chunk(&mut png, b"IHDR", &ihdr);

        let raw_scanline = [0u8, 24, 34, 52, 255];
        let mut zlib = Vec::with_capacity(16);
        zlib.push(0x78);
        zlib.push(0x01);
        zlib.push(0x01); // BFINAL=1, BTYPE=00 (stored)
        let len = raw_scanline.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw_scanline);
        zlib.extend_from_slice(&adler32(&raw_scanline).to_be_bytes());
        push_png_chunk(&mut png, b"IDAT", &zlib);
        push_png_chunk(&mut png, b"IEND", &[]);

        let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
        format!("data:image/png;base64,{encoded}")
    })
}

fn build_sandbox_isolated_shell_cmd(
    command: &str,
    effective_cwd: Option<&StdPath>,
) -> std::result::Result<Command, String> {
    let backend = std::env::var(FABUSHI_SANDBOX_BACKEND_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let nsjail_chroot = std::env::var("FABUSHI_NSJAIL_CHROOT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    build_sandbox_isolated_shell_cmd_with_env(
        command,
        effective_cwd,
        backend.as_deref(),
        nsjail_chroot.as_deref(),
    )
}

fn build_sandbox_isolated_shell_cmd_with_env(
    command: &str,
    effective_cwd: Option<&StdPath>,
    backend: Option<&str>,
    nsjail_chroot: Option<&str>,
) -> std::result::Result<Command, String> {
    let Some(runner) = backend.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(
            "sandbox_isolation_unavailable: CloudSandbox shell execution is disabled unless an isolated sandbox runner is configured via FABUSHI_SANDBOX_BACKEND"
                .to_string(),
        );
    };
    let lower = runner.to_ascii_lowercase();
    if lower == "bwrap" || lower.ends_with("/bwrap") {
        let mut c = Command::new(runner);
        c.args(["--unshare-all", "--die-with-parent", "--new-session"]);
        if let Some(dir) = effective_cwd {
            c.arg("--bind").arg(dir).arg("/workspace");
            c.args(["--chdir", "/workspace"]);
        }
        c.args([
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind",
            "/bin",
            "/bin",
            "--ro-bind",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--",
            "/bin/sh",
            "-c",
            command,
        ]);
        Ok(c)
    } else if lower == "nsjail" || lower.ends_with("/nsjail") {
        let Some(chroot_dir) = nsjail_chroot.map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(
                "sandbox_isolation_unavailable: nsjail requires an explicit isolated rootfs via FABUSHI_NSJAIL_CHROOT"
                    .to_string(),
            );
        };
        if StdPath::new(chroot_dir) == StdPath::new("/") {
            return Err(
                "sandbox_isolation_unavailable: FABUSHI_NSJAIL_CHROOT must not point to host root `/`"
                    .to_string(),
            );
        }
        let mut c = Command::new(runner);
        c.args(["--mode", "o", "--disable_proc", "--chroot", chroot_dir]);
        if let Some(dir) = effective_cwd {
            c.arg("--bindmount")
                .arg(format!("{}:/workspace", dir.display()));
            c.args(["--cwd", "/workspace"]);
        }
        c.args(["--", "/bin/sh", "-c", command]);
        Ok(c)
    } else {
        Err(format!(
            "sandbox_isolation_unavailable: Unsupported FABUSHI_SANDBOX_BACKEND `{runner}` (supported: bwrap, nsjail)"
        ))
    }
}

async fn execute_local_fs_and_shell_op(
    node_id: &str,
    command_id: &str,
    op: &RemoteComputerOp,
    workdir: Option<&StdPath>,
    contain_to_workdir: bool,
    allow_host_shell: bool,
    executed_by: &str,
) -> RemoteComputerCommandResult {
    let started = Instant::now();
    let base_canon = if let Some(dir) = workdir {
        if let Err(err) = tokio::fs::create_dir_all(dir).await {
            return RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node_id.to_string(),
                ok: false,
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("Failed to prepare workdir: {err}"),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by: executed_by.to_string(),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
        match std::fs::canonicalize(dir) {
            Ok(c) => Some(c),
            Err(err) => {
                return RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node_id.to_string(),
                    ok: false,
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!("Failed to canonicalize workdir: {err}"),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: executed_by.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        }
    } else {
        None
    };

    let resolve_path = |raw: &str| -> CoreResult<PathBuf> {
        if contain_to_workdir {
            let base = base_canon.as_deref().ok_or_else(|| {
                TelegramError::Internal("Sandbox base directory missing".to_string())
            })?;
            let resolved = resolve_contained_path(base, raw)?;
            canonicalize_under_sandbox_for_existing(base, &resolved)?;
            Ok(resolved)
        } else if let Some(base) = base_canon.as_deref() {
            let p = StdPath::new(raw.trim());
            if p.is_absolute() {
                Ok(p.to_path_buf())
            } else {
                Ok(base.join(p))
            }
        } else {
            Ok(PathBuf::from(raw.trim()))
        }
    };

    match op {
        RemoteComputerOp::TestConnection => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: true,
            exit_code: 0,
            stdout: format!(
                "{executed_by} online (workdir={})",
                base_canon.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "default".to_string())
            ),
            stderr: String::new(),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::CaptureScreen => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: true,
            exit_code: 0,
            stdout: "Captured headless display frame".to_string(),
            stderr: String::new(),
            entries: Vec::new(),
            frame_data_url: Some(headless_frame_data_url().to_string()),
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::GuiInput { action, .. } => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: false,
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("GUI input `{action}` is unavailable in headless {executed_by}"),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::ReadFile { path, max_bytes } => {
            let target = match resolve_path(path) {
                Ok(p) => p,
                Err(e) => {
                    return RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node_id.to_string(),
                        ok: false,
                        exit_code: 403,
                        stdout: String::new(),
                        stderr: e.to_string(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: executed_by.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
            };
            let cap = max_bytes.unwrap_or(MAX_READ_BYTES_DEFAULT).clamp(1, MAX_READ_BYTES_CAP);
            match tokio::fs::File::open(&target).await {
                Ok(mut f) => {
                    let mut buf = vec![0u8; cap];
                    let mut read_total = 0usize;
                    while read_total < cap {
                        match f.read(&mut buf[read_total..]).await {
                            Ok(0) => break,
                            Ok(n) => read_total += n,
                            Err(e) => {
                                return RemoteComputerCommandResult {
                                    command_id: command_id.to_string(),
                                    node_id: node_id.to_string(),
                                    ok: false,
                                    exit_code: 1,
                                    stdout: String::new(),
                                    stderr: format!("Read error: {e}"),
                                    entries: Vec::new(),
                                    frame_data_url: None,
                                    executed_by: executed_by.to_string(),
                                    duration_ms: started.elapsed().as_millis() as u64,
                                };
                            }
                        }
                    }
                    let text = String::from_utf8_lossy(&buf[..read_total]).to_string();
                    RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node_id.to_string(),
                        ok: true,
                        exit_code: 0,
                        stdout: text,
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: executed_by.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                    }
                }
                Err(e) => RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node_id.to_string(),
                    ok: false,
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!("Failed to open `{path}`: {e}"),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: executed_by.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                },
            }
        }
        RemoteComputerOp::WriteFile {
            path,
            content,
            create_dirs,
        } => {
            let target = match resolve_path(path) {
                Ok(p) => p,
                Err(e) => {
                    return RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node_id.to_string(),
                        ok: false,
                        exit_code: 403,
                        stdout: String::new(),
                        stderr: e.to_string(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: executed_by.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
            };
            if *create_dirs {
                if let Some(parent) = target.parent() {
                    if let Err(e) = tokio::fs::create_dir_all(parent).await {
                        return RemoteComputerCommandResult {
                            command_id: command_id.to_string(),
                            node_id: node_id.to_string(),
                            ok: false,
                            exit_code: 1,
                            stdout: String::new(),
                            stderr: format!("Failed to create parent directories: {e}"),
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: executed_by.to_string(),
                            duration_ms: started.elapsed().as_millis() as u64,
                        };
                    }
                }
            }
            match tokio::fs::write(&target, content.as_bytes()).await {
                Ok(()) => RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node_id.to_string(),
                    ok: true,
                    exit_code: 0,
                    stdout: format!("Wrote {} bytes to {}", content.len(), target.display()),
                    stderr: String::new(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: executed_by.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                },
                Err(e) => RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node_id.to_string(),
                    ok: false,
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!("Failed to write `{path}`: {e}"),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: executed_by.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                },
            }
        }
        RemoteComputerOp::ListDir { path } => {
            let target = match resolve_path(path) {
                Ok(p) => p,
                Err(e) => {
                    return RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node_id.to_string(),
                        ok: false,
                        exit_code: 403,
                        stdout: String::new(),
                        stderr: e.to_string(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: executed_by.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
            };
            match tokio::fs::read_dir(&target).await {
                Ok(mut dir) => {
                    let mut entries = Vec::new();
                    while let Ok(Some(ent)) = dir.next_entry().await {
                        let name = ent.file_name().to_string_lossy().to_string();
                        let suffix = match ent.file_type().await { Ok(ft) if ft.is_dir() => "/", _ => "", };
                        entries.push(format!("{name}{suffix}"));
                    }
                    entries.sort();
                    let stdout = entries.join("\n");
                    RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node_id.to_string(),
                        ok: true,
                        exit_code: 0,
                        stdout,
                        stderr: String::new(),
                        entries,
                        frame_data_url: None,
                        executed_by: executed_by.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                    }
                }
                Err(e) => RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node_id.to_string(),
                    ok: false,
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!("Failed to list `{path}`: {e}"),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: executed_by.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                },
            }
        }
        RemoteComputerOp::ShellExec {
            command,
            cwd,
            timeout_ms,
        } => {
            let effective_cwd = match cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw) => match resolve_path(raw) {
                    Ok(p) => Some(p),
                    Err(e) => {
                        return RemoteComputerCommandResult {
                            command_id: command_id.to_string(),
                            node_id: node_id.to_string(),
                            ok: false,
                            exit_code: 403,
                            stdout: String::new(),
                            stderr: e.to_string(),
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: executed_by.to_string(),
                            duration_ms: started.elapsed().as_millis() as u64,
                        };
                    }
                },
                None => base_canon,
            };

            let cmd = if allow_host_shell {
                let mut c = if cfg!(target_os = "windows") {
                    let mut c = Command::new("cmd");
                    c.args(["/C", command]);
                    c
                } else {
                    let mut c = Command::new("sh");
                    c.args(["-c", command]);
                    c
                };
                if let Some(dir) = effective_cwd {
                    c.current_dir(dir);
                }
                c
            } else {
                match build_sandbox_isolated_shell_cmd(command, effective_cwd.as_deref()) {
                    Ok(c) => c,
                    Err(reason) => {
                        return RemoteComputerCommandResult {
                            command_id: command_id.to_string(),
                            node_id: node_id.to_string(),
                            ok: false,
                            exit_code: 503,
                            stdout: String::new(),
                            stderr: reason,
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: executed_by.to_string(),
                            duration_ms: started.elapsed().as_millis() as u64,
                        };
                    }
                }
            };
            let wait_ms = timeout_ms
                .unwrap_or(REMOTE_EXEC_TIMEOUT_MS_DEFAULT)
                .clamp(500, REMOTE_EXEC_TIMEOUT_MS_MAX);

            match run_command_bounded(cmd, wait_ms, MAX_OUTPUT_BYTES, true, &[]).await {
                Ok((status, out_bytes, err_bytes)) => {
                    let exit_code = status.code().unwrap_or(if status.success() { 0 } else { 1 });
                    RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node_id.to_string(),
                        ok: status.success(),
                        exit_code,
                        stdout: truncate_output_utf8(&out_bytes, MAX_OUTPUT_BYTES),
                        stderr: truncate_output_utf8(&err_bytes, MAX_OUTPUT_BYTES),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: executed_by.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                    }
                }
                Err(BoundedCmdError::Spawn(e)) => RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node_id.to_string(),
                    ok: false,
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!("Failed to spawn shell command: {e}"),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: executed_by.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                },
                Err(BoundedCmdError::TimedOut) => RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node_id.to_string(),
                    ok: false,
                    exit_code: 124,
                    stdout: String::new(),
                    stderr: format!("Shell command timed out after {wait_ms}ms"),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: executed_by.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                },
            }
        }
        RemoteComputerOp::TerminalOp {
            op: term_op,
            command,
            timeout_ms,
            ..
        } => {
            if term_op == "exec" {
                let cmd_str = command.as_deref().unwrap_or("").trim();
                if cmd_str.is_empty() {
                    return RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node_id.to_string(),
                        ok: false,
                        exit_code: 400,
                        stdout: String::new(),
                        stderr: "Missing command for terminal exec".to_string(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: executed_by.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
                let cmd = if allow_host_shell {
                    let mut c = if cfg!(target_os = "windows") {
                        let mut c = Command::new("cmd");
                        c.args(["/C", cmd_str]);
                        c
                    } else {
                        let mut c = Command::new("sh");
                        c.args(["-c", cmd_str]);
                        c
                    };
                    if let Some(dir) = base_canon {
                        c.current_dir(dir);
                    }
                    c
                } else {
                    match build_sandbox_isolated_shell_cmd(cmd_str, base_canon.as_deref()) {
                        Ok(c) => c,
                        Err(reason) => {
                            return RemoteComputerCommandResult {
                                command_id: command_id.to_string(),
                                node_id: node_id.to_string(),
                                ok: false,
                                exit_code: 503,
                                stdout: String::new(),
                                stderr: reason,
                                entries: Vec::new(),
                                frame_data_url: None,
                                executed_by: executed_by.to_string(),
                                duration_ms: started.elapsed().as_millis() as u64,
                            };
                        }
                    }
                };
                let wait_ms = timeout_ms
                    .unwrap_or(REMOTE_EXEC_TIMEOUT_MS_DEFAULT)
                    .clamp(500, REMOTE_EXEC_TIMEOUT_MS_MAX);
                match run_command_bounded(cmd, wait_ms, MAX_OUTPUT_BYTES, true, &[]).await {
                    Ok((status, out_bytes, err_bytes)) => {
                        let exit_code = status.code().unwrap_or(if status.success() { 0 } else { 1 });
                        RemoteComputerCommandResult {
                            command_id: command_id.to_string(),
                            node_id: node_id.to_string(),
                            ok: status.success(),
                            exit_code,
                            stdout: truncate_output_utf8(&out_bytes, MAX_OUTPUT_BYTES),
                            stderr: truncate_output_utf8(&err_bytes, MAX_OUTPUT_BYTES),
                            entries: Vec::new(),
                            frame_data_url: None,
                            executed_by: executed_by.to_string(),
                            duration_ms: started.elapsed().as_millis() as u64,
                        }
                    }
                    Err(BoundedCmdError::Spawn(e)) => RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node_id.to_string(),
                        ok: false,
                        exit_code: 1,
                        stdout: String::new(),
                        stderr: format!("Failed to spawn terminal exec command: {e}"),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: executed_by.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                    },
                    Err(BoundedCmdError::TimedOut) => RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node_id.to_string(),
                        ok: false,
                        exit_code: 124,
                        stdout: String::new(),
                        stderr: format!("Terminal command timed out after {wait_ms}ms"),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: executed_by.to_string(),
                        duration_ms: started.elapsed().as_millis() as u64,
                    },
                }
            } else {
                RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node_id.to_string(),
                    ok: true,
                    exit_code: 0,
                    stdout: json!({ "terminal_op": term_op, "sessions": [] }).to_string(),
                    stderr: String::new(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: executed_by.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            }
        }
        RemoteComputerOp::DisplayList => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: true,
            exit_code: 0,
            stdout: json!([{
                "display_id": 0,
                "name": "Headless Display",
                "width": 1920,
                "height": 1080,
                "scale_factor_x100": 100,
                "is_primary": true,
                "is_virtual": true,
                "refresh_hz": 60
            }]).to_string(),
            stderr: String::new(),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::AccessibilityTree { .. } => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: false,
            exit_code: 503,
            stdout: String::new(),
            stderr: format!("Accessibility tree is unavailable in headless {executed_by}"),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::ClipboardGet => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: true,
            exit_code: 0,
            stdout: json!({ "mime_type": "text/plain", "text": "" }).to_string(),
            stderr: String::new(),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::MouseAction { action, .. } => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: false,
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("Mouse action `{action}` is unavailable in headless {executed_by}"),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::KeyboardAction { action, .. } => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: false,
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("Keyboard action `{action}` is unavailable in headless {executed_by}"),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::SemanticAction { element_id, action, .. } => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: false,
            exit_code: 1,
            stdout: String::new(),
            stderr: format!(
                "Semantic UI action `{action}` on `{element_id}` is unavailable in headless {executed_by}"
            ),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::GetCapabilities => {
            let unavailable = |limitation: &str| CapabilityEntryDto {
                supported: false,
                backend: None,
                limitation: Some(limitation.to_string()),
            };
            let caps = HostCapabilitiesDto {
                os: std::env::consts::OS.to_string(),
                arch: std::env::consts::ARCH.to_string(),
                daemon_version: env!("CARGO_PKG_VERSION").to_string(),
                runtime_kind: executed_by.to_string(),
                a11y: unavailable("Headless sandbox has no interactive accessibility tree"),
                background_input: unavailable("Headless sandbox has no GUI windowing session"),
                window_capture: unavailable("Headless sandbox has no interactive window server"),
                desktop_stream: unavailable("Headless sandbox has no interactive desktop stream"),
                h264_hw: unavailable("Hardware video encoder unavailable in headless sandbox"),
                audio_loopback: unavailable("Audio loopback unavailable in headless sandbox"),
                cursor_shape: unavailable("Cursor tracking unavailable in headless sandbox"),
                local_vm: unavailable("Nested VM runtime unavailable inside cloud sandbox"),
                features: std::collections::BTreeMap::new(),
                single_window_capture_supported: false,
                background_pixel_input_supported: false,
                focus_auto_restore_supported: false,
                active_cua_backend: None,
            };
            RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node_id.to_string(),
                ok: true,
                exit_code: 0,
                stdout: serde_json::to_string(&caps).unwrap_or_default(),
                stderr: String::new(),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by: executed_by.to_string(),
                duration_ms: started.elapsed().as_millis() as u64,
            }
        }
        RemoteComputerOp::ListPresence => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: true,
            exit_code: 0,
            stdout: "[]".to_string(),
            stderr: String::new(),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::ListApps
        | RemoteComputerOp::ListWindows { .. }
        | RemoteComputerOp::GetWindowState { .. }
        | RemoteComputerOp::TargetedAction { .. }
        | RemoteComputerOp::InvokeMenu { .. }
        | RemoteComputerOp::WindowManage { .. }
        | RemoteComputerOp::LaunchApp { .. }
        | RemoteComputerOp::KillApp { .. }
        | RemoteComputerOp::ClipboardRead { .. }
        | RemoteComputerOp::ClipboardWrite { .. }
        | RemoteComputerOp::VerifyState { .. } => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: false,
            exit_code: 503,
            stdout: String::new(),
            stderr: format!(
                "Operation `{}` is unavailable in headless {executed_by}",
                op_summary(op)
            ),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
        RemoteComputerOp::CaptureFrame { .. }
        | RemoteComputerOp::PointerEvent { .. }
        | RemoteComputerOp::KeyEvent { .. }
        | RemoteComputerOp::SetStreamConfig { .. }
        | RemoteComputerOp::SyncClipboard { .. }
        | RemoteComputerOp::TerminalStreamRead { .. }
        | RemoteComputerOp::FileTransferOp { .. }
        | RemoteComputerOp::GetSessionTelemetry
        | RemoteComputerOp::ClipboardSet { .. }
        | RemoteComputerOp::PowerAction { .. }
        | RemoteComputerOp::DisplaySwitch { .. }
        | RemoteComputerOp::PrivacyScreenToggle { .. }
        | RemoteComputerOp::FileChunkOp { .. } => RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: false,
            exit_code: 1,
            stdout: String::new(),
            stderr: format!("Operation `{}` requires an interactive local desktop host", op_summary(op)),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: executed_by.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        },
    }
}

fn resolve_agent_exec_url(node: &ComputerNodeDto) -> CoreResult<String> {
    if let Some(raw) = node
        .agent_endpoint_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !(raw.starts_with("http://") || raw.starts_with("https://")) {
            return Err(TelegramError::Validation(format!(
                "Agent endpoint URL must use http:// or https://: `{raw}`"
            )));
        }
        let trimmed = raw.trim_end_matches('/');
        if trimmed.ends_with("/api/v1/computer-agent/exec") || trimmed.ends_with("/exec") {
            return Ok(trimmed.to_string());
        }
        return Ok(format!("{trimmed}/api/v1/computer-agent/exec"));
    }

    let host = node
        .host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TelegramError::Validation(
                "Cloud agent node requires agent_endpoint_url or host".to_string(),
            )
        })?;
    let port = node.ssh_port.unwrap_or(8080);
    Ok(format!("http://{host}:{port}/api/v1/computer-agent/exec"))
}

fn shell_quote_posix(s: &str) -> String {
    let escaped = s.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

fn validate_ssh_token(field_name: &str, value: &str) -> CoreResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(TelegramError::Validation(format!(
            "Invalid SSH {field_name}: `{trimmed}`"
        )));
    }
    Ok(trimmed.to_string())
}

fn build_remote_posix_script(op: &RemoteComputerOp, workdir: Option<&str>) -> String {
    let join_with_workdir = |raw: &str| -> String {
        let trimmed = raw.trim();
        if trimmed.starts_with('/') || trimmed.starts_with("~/") {
            trimmed.to_string()
        } else if let Some(wd) = workdir.map(str::trim).filter(|s| !s.is_empty()) {
            format!("{}/{}", wd.trim_end_matches('/'), trimmed)
        } else {
            trimmed.to_string()
        }
    };

    match op {
        RemoteComputerOp::TestConnection => {
            "printf 'gpui-cloud-ok:%s\\n' \"$(uname -srm)\"".to_string()
        }
        RemoteComputerOp::ShellExec { command, cwd, .. } => {
            let effective_cwd = cwd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    workdir
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                });
            if let Some(dir) = effective_cwd {
                format!("cd {} && {}", shell_quote_posix(&dir), command)
            } else {
                command.clone()
            }
        }
        RemoteComputerOp::ReadFile { path, max_bytes } => {
            let cap = max_bytes
                .unwrap_or(MAX_READ_BYTES_DEFAULT)
                .clamp(1, MAX_READ_BYTES_CAP);
            let target = shell_quote_posix(&join_with_workdir(path));
            format!("head -c {cap} {target}")
        }
        RemoteComputerOp::WriteFile {
            path,
            content,
            create_dirs,
        } => {
            let full = join_with_workdir(path);
            let target = shell_quote_posix(&full);
            let b64 = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
            let dir_part = if *create_dirs {
                format!("mkdir -p \"$(dirname {target})\" && ")
            } else {
                String::new()
            };
            format!(
                "{dir_part}printf '%s' '{}' | (base64 -d 2>/dev/null || base64 -D) > {target}",
                b64
            )
        }
        RemoteComputerOp::ListDir { path } => {
            let target = shell_quote_posix(&join_with_workdir(path));
            format!("ls -1A {target}")
        }
        RemoteComputerOp::CaptureScreen => {
            "echo 'capture_screen is unsupported without a remote graphical agent' >&2; exit 1"
                .to_string()
        }
        RemoteComputerOp::GuiInput { action, .. } => {
            format!(
                "echo {} >&2; exit 1",
                shell_quote_posix(&format!(
                    "gui_input `{action}` requires an HTTP desktop/agent endpoint"
                ))
            )
        }
        RemoteComputerOp::TerminalOp {
            op: term_op,
            command,
            ..
        } if term_op == "exec" => {
            let cmd_str = command.as_deref().unwrap_or("");
            if let Some(wd) = workdir.map(str::trim).filter(|s| !s.is_empty()) {
                format!("cd {} && {}", shell_quote_posix(wd), cmd_str)
            } else {
                cmd_str.to_string()
            }
        }
        other => {
            format!(
                "echo {} >&2; exit 1",
                shell_quote_posix(&format!(
                    "Operation `{}` requires an interactive Fabushi host",
                    op_summary(other)
                ))
            )
        }
    }
}

enum BoundedCmdError {
    Spawn(std::io::Error),
    TimedOut,
}

#[cfg(unix)]
fn kill_process_group_unix(pid: u32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if let Ok(pgid) = i32::try_from(pid) {
        if pgid > 1 {
            // SIGKILL (9) to entire child process group (`-pgid`) so grandchildren cannot outlive timeout.
            unsafe {
                let _ = kill(-pgid, 9);
            }
        }
    }
}

async fn read_pipe_bounded<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(max_bytes.min(8192));
    let mut chunk = [0u8; 4096];
    let limit = max_bytes.saturating_add(1);
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < limit {
                    let take = (limit - out.len()).min(n);
                    out.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    out
}

/// Spawns `cmd` with optional secret-stripping minimal env, Unix process-group isolation
/// (`process_group(0)` + `killpg` on timeout), and strictly bounded stdout/stderr streaming
/// capture (never buffers unbounded process output into RAM).
async fn run_command_bounded(
    mut cmd: Command,
    timeout_ms: u64,
    max_bytes: usize,
    strip_server_env: bool,
    extra_env: &[(&str, &str)],
) -> std::result::Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>), BoundedCmdError> {
    if strip_server_env {
        cmd.env_clear();
        const SAFE_ENV_KEYS: &[&str] = &[
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "TERM",
            "TMPDIR",
            "TEMP",
            "TMP",
            "SYSTEMROOT",
            "WINDIR",
            "COMSPEC",
        ];
        for key in SAFE_ENV_KEYS {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
        if std::env::var_os("PATH").is_none() {
            cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
        }
    }
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(BoundedCmdError::Spawn)?;
    #[cfg(unix)]
    let child_pid = child.id();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let wait_fut = async {
        let out_fut = async {
            match stdout_pipe {
                Some(r) => read_pipe_bounded(r, max_bytes).await,
                None => Vec::new(),
            }
        };
        let err_fut = async {
            match stderr_pipe {
                Some(r) => read_pipe_bounded(r, max_bytes).await,
                None => Vec::new(),
            }
        };
        let (stdout_buf, stderr_buf, status_res) = tokio::join!(out_fut, err_fut, child.wait());
        let status = status_res.map_err(BoundedCmdError::Spawn)?;
        Ok((status, stdout_buf, stderr_buf))
    };

    match tokio::time::timeout(Duration::from_millis(timeout_ms), wait_fut).await {
        Ok(res) => res,
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = child_pid {
                kill_process_group_unix(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(BoundedCmdError::TimedOut)
        }
    }
}

/// Validates an outbound cloud SSH `(host, port)` target against SSRF policy
/// (private/loopback/CGNAT/link-local/IMDS IPs and internal hostnames) BEFORE spawning `ssh`.
pub async fn validate_ssh_host_port(
    host: &str,
    port: u16,
    allow_private_nets: bool,
) -> std::result::Result<(), String> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err("SSH host cannot be empty".to_string());
    }
    if port == 0 {
        return Err("SSH port must be between 1 and 65535".to_string());
    }
    let normalized = trimmed.trim_start_matches('[').trim_end_matches(']');
    let url_host = if normalized.contains(':') {
        format!("[{normalized}]")
    } else {
        normalized.to_string()
    };
    let synthetic_url = format!("http://{url_host}:{port}/");
    crate::security::ssrf::validate_outbound_url(&synthetic_url, allow_private_nets)
        .await
        .map(|_| ())
}

fn resolve_managed_ssh_known_hosts_path(owner_user_id: u64, node_id: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(owner_user_id.to_le_bytes());
    hasher.update(b":");
    hasher.update(node_id.as_bytes());
    let digest = hasher.finalize();
    let mut node_hash = String::with_capacity(24);
    for b in &digest[..12] {
        node_hash.push_str(&format!("{b:02x}"));
    }

    let base = if let Ok(explicit) = std::env::var("FABUSHI_SSH_KNOWN_HOSTS_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            PathBuf::from(trimmed)
        } else {
            std::env::temp_dir().join("fabushi_ssh_known_hosts")
        }
    } else {
        std::env::var("FABUSHI_HOME")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(|h| PathBuf::from(h).join(".fabushi"))
            })
            .unwrap_or_else(|| std::env::temp_dir().join("fabushi_ssh"))
            .join("ssh_known_hosts")
    };
    let user_dir = base.join(format!("u_{owner_user_id}"));
    let _ = std::fs::create_dir_all(&user_dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&user_dir, std::fs::Permissions::from_mode(0o700));
    }
    user_dir.join(format!("{node_hash}.known_hosts"))
}

async fn execute_cloud_operation_with_secret(
    ssrf_allow_private_nets: bool,
    node: &ComputerNodeDto,
    secret: Option<Zeroizing<String>>,
    command_id: &str,
    op: &RemoteComputerOp,
) -> RemoteComputerCommandResult {
    let started = Instant::now();
    let method = node.auth_method.unwrap_or(CloudAuthMethod::SshPassword);
    let executed_by = format!(
        "{}:{}",
        method.as_str(),
        node.host
            .as_deref()
            .or(node.agent_endpoint_url.as_deref())
            .unwrap_or(&node.node_id)
    );

    if method == CloudAuthMethod::AgentHttpToken {
        let url = match resolve_agent_exec_url(node) {
            Ok(u) => u,
            Err(e) => {
                return RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node.node_id.clone(),
                    ok: false,
                    exit_code: 400,
                    stdout: String::new(),
                    stderr: e.to_string(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by,
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        };
        let validated =
            match crate::security::ssrf::validate_outbound_url(&url, ssrf_allow_private_nets).await
            {
                Ok(v) => v,
                Err(reason) => {
                    return RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node.node_id.clone(),
                        ok: false,
                        exit_code: 403,
                        stdout: String::new(),
                        stderr: format!("Cloud agent endpoint blocked by SSRF policy: {reason}"),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
            };
        let http_client = match crate::security::ssrf::ssrf_http_client_for(
            &validated,
            false,
            Duration::from_secs(10),
            Duration::from_secs(30),
        ) {
            Ok(c) => c,
            Err(e) => {
                return RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node.node_id.clone(),
                    ok: false,
                    exit_code: 500,
                    stdout: String::new(),
                    stderr: format!("Failed to build SSRF-safe HTTP client: {e}"),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by,
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        };
        let Some(token) = secret.filter(|s| !s.trim().is_empty()) else {
            return RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node.node_id.clone(),
                ok: false,
                exit_code: 401,
                stdout: String::new(),
                stderr: "Missing encrypted agent HTTP token".to_string(),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        };

        let body = json!({
            "command_id": command_id,
            "node_id": node.node_id,
            "workdir": node.workdir,
            "operation": op,
        });

        match http_client
            .post(&url)
            .bearer_auth(token.as_str().trim())
            .json(&body)
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status();
                let text = crate::security::ssrf::read_response_bytes_bounded(
                    resp,
                    MAX_OUTPUT_BYTES.saturating_mul(2),
                )
                .await
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
                if status.is_success() {
                    if let Ok(mut parsed) =
                        serde_json::from_str::<RemoteComputerCommandResult>(&text)
                    {
                        if parsed.command_id.is_empty() {
                            parsed.command_id = command_id.to_string();
                        }
                        if parsed.node_id.is_empty() {
                            parsed.node_id = node.node_id.clone();
                        }
                        if parsed.executed_by.is_empty() {
                            parsed.executed_by = executed_by;
                        }
                        return parsed;
                    }
                    return RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node.node_id.clone(),
                        ok: true,
                        exit_code: 0,
                        stdout: truncate_output_utf8(text.as_bytes(), MAX_OUTPUT_BYTES),
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
                RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node.node_id.clone(),
                    ok: false,
                    exit_code: status.as_u16() as i32,
                    stdout: String::new(),
                    stderr: format!(
                        "Remote HTTP agent error ({status}): {}",
                        truncate_output_utf8(text.as_bytes(), MAX_OUTPUT_BYTES)
                    ),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by,
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            }
            Err(e) => RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node.node_id.clone(),
                ok: false,
                exit_code: 502,
                stdout: String::new(),
                stderr: format!("Failed to reach remote HTTP agent `{url}`: {e}"),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by,
                duration_ms: started.elapsed().as_millis() as u64,
            },
        }
    } else {
        // SSH transport (SshPrivateKey or SshPassword)
        let host = match validate_ssh_token("host", node.host.as_deref().unwrap_or("")) {
            Ok(h) => h,
            Err(e) => {
                return RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node.node_id.clone(),
                    ok: false,
                    exit_code: 400,
                    stdout: String::new(),
                    stderr: e.to_string(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by,
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        };
        let username =
            match validate_ssh_token("username", node.ssh_username.as_deref().unwrap_or("root")) {
                Ok(u) => u,
                Err(e) => {
                    return RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node.node_id.clone(),
                        ok: false,
                        exit_code: 400,
                        stdout: String::new(),
                        stderr: e.to_string(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
            };
        let port = node.ssh_port.unwrap_or(22);
        if let Err(reason) = validate_ssh_host_port(&host, port, ssrf_allow_private_nets).await {
            return RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node.node_id.clone(),
                ok: false,
                exit_code: 403,
                stdout: String::new(),
                stderr: format!("Cloud SSH target blocked by SSRF policy: {reason}"),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
        let Some(secret_val) = secret.filter(|s| !s.is_empty()) else {
            return RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node.node_id.clone(),
                ok: false,
                exit_code: 401,
                stdout: String::new(),
                stderr: "Missing encrypted SSH credential".to_string(),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        };

        let temp_guard = match TempDirGuard::create("gpui-ssh") {
            Ok(g) => g,
            Err(e) => {
                return RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node.node_id.clone(),
                    ok: false,
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!("Failed to prepare SSH temp directory: {e}"),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by,
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        };

        let known_hosts_path =
            resolve_managed_ssh_known_hosts_path(node.owner_user_id, &node.node_id);
        let mut cmd = Command::new("ssh");
        cmd.arg("-o")
            .arg("ConnectTimeout=10")
            .arg("-o")
            .arg("StrictHostKeyChecking=accept-new")
            .arg("-o")
            .arg(format!("UserKnownHostsFile={}", known_hosts_path.display()))
            .arg("-p")
            .arg(port.to_string());

        let mut ssh_extra_env: Vec<(&str, String)> = Vec::new();
        match method {
            CloudAuthMethod::SshPrivateKey => {
                let key_path = temp_guard.path().join("id_key");
                let mut key_contents = secret_val.as_str().trim_end_matches('\r').to_string();
                if !key_contents.ends_with('\n') {
                    key_contents.push('\n');
                }
                if let Err(e) = std::fs::write(&key_path, key_contents.as_bytes()) {
                    return RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node.node_id.clone(),
                        ok: false,
                        exit_code: 1,
                        stdout: String::new(),
                        stderr: format!("Failed to write temp SSH key: {e}"),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
                }
                cmd.arg("-i")
                    .arg(&key_path)
                    .arg("-o")
                    .arg("IdentitiesOnly=yes")
                    .arg("-o")
                    .arg("BatchMode=yes");
            }
            CloudAuthMethod::SshPassword => {
                let askpass_path = temp_guard.path().join("askpass.sh");
                let script = "#!/bin/sh\nprintf '%s\\n' \"$GPUI_SSH_PASS\"\n";
                if let Err(e) = std::fs::write(&askpass_path, script.as_bytes()) {
                    return RemoteComputerCommandResult {
                        command_id: command_id.to_string(),
                        node_id: node.node_id.clone(),
                        ok: false,
                        exit_code: 1,
                        stdout: String::new(),
                        stderr: format!("Failed to prepare SSH askpass helper: {e}"),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &askpass_path,
                        std::fs::Permissions::from_mode(0o700),
                    );
                }
                cmd.arg("-o")
                    .arg("BatchMode=no")
                    .arg("-o")
                    .arg("PubkeyAuthentication=no")
                    .arg("-o")
                    .arg("PreferredAuthentications=password,keyboard-interactive");
                ssh_extra_env.push(("SSH_ASKPASS", askpass_path.to_string_lossy().to_string()));
                ssh_extra_env.push(("SSH_ASKPASS_REQUIRE", "force".to_string()));
                ssh_extra_env.push(("DISPLAY", "gpui-ssh-askpass:0".to_string()));
                ssh_extra_env.push(("GPUI_SSH_PASS", secret_val.as_str().to_string()));
                cmd.stdin(std::process::Stdio::null());
            }
            CloudAuthMethod::AgentHttpToken => unreachable!(),
        }

        let remote_script = build_remote_posix_script(op, node.workdir.as_deref());
        let remote_cmd = format!("sh -lc {}", shell_quote_posix(&remote_script));
        cmd.arg("--")
            .arg(format!("{username}@{host}"))
            .arg(remote_cmd);

        let timeout_ms = match op {
            RemoteComputerOp::ShellExec { timeout_ms, .. } => timeout_ms
                .unwrap_or(REMOTE_EXEC_TIMEOUT_MS_DEFAULT)
                .clamp(1_000, REMOTE_EXEC_TIMEOUT_MS_MAX),
            _ => REMOTE_EXEC_TIMEOUT_MS_DEFAULT,
        };

        let extra_env_refs: Vec<(&str, &str)> = ssh_extra_env
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect();
        let result = run_command_bounded(cmd, timeout_ms, MAX_OUTPUT_BYTES, true, &extra_env_refs).await;
        drop(temp_guard);

        match result {
            Ok((status, out_bytes, err_bytes)) => {
                let exit_code = status
                    .code()
                    .unwrap_or(if status.success() { 0 } else { 1 });
                let stdout = truncate_output_utf8(&out_bytes, MAX_OUTPUT_BYTES);
                let entries = if matches!(op, RemoteComputerOp::ListDir { .. }) && status.success()
                {
                    stdout
                        .lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect()
                } else {
                    Vec::new()
                };
                RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node.node_id.clone(),
                    ok: status.success(),
                    exit_code,
                    stdout,
                    stderr: truncate_output_utf8(&err_bytes, MAX_OUTPUT_BYTES),
                    entries,
                    frame_data_url: None,
                    executed_by,
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            }
            Err(BoundedCmdError::Spawn(e)) => RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node.node_id.clone(),
                ok: false,
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("Failed to invoke ssh client: {e}"),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by,
                duration_ms: started.elapsed().as_millis() as u64,
            },
            Err(BoundedCmdError::TimedOut) => RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node.node_id.clone(),
                ok: false,
                exit_code: 124,
                stdout: String::new(),
                stderr: format!("SSH operation timed out after {timeout_ms}ms"),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by,
                duration_ms: started.elapsed().as_millis() as u64,
            },
        }
    }
}

fn validate_target_bot_exists(
    state: &AppState,
    bot_id: u64,
) -> std::result::Result<UserRecord, Response> {
    if bot_id == 0 || i64::try_from(bot_id).is_err() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_bot_id",
            "bot_id must be a positive integer",
        ));
    }
    match state.db.get_user(UserId(bot_id)) {
        Ok(Some(u)) if u.is_bot => Ok(u),
        Ok(Some(_)) => Err(err_resp(
            StatusCode::BAD_REQUEST,
            "not_a_bot",
            "Target user_id is not a bot account",
        )),
        Ok(None) => Err(err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Target bot user not found",
        )),
        Err(e) => Err(map_telegram_err(e)),
    }
}

fn authorize_bot_computer_access(
    state: &AppState,
    user_id: UserId,
    bot_id: u64,
) -> std::result::Result<bool, Response> {
    let owns_bot = crate::routes::hermes::caller_owns_bot_or_admin(state, user_id, bot_id).is_ok();
    if owns_bot {
        return Ok(true);
    }
    if crate::routes::hermes::bot_has_human_owner(state, bot_id)
        || crate::routes::hermes::is_official_bot(state, bot_id)
    {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only bot owner or server admin can access or configure this bot's computer profile",
        ));
    }
    Ok(false)
}

// ============================================================================
// HTTP Route Handlers
// ============================================================================

pub async fn computers_list(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let req_dev = header_device_id(&headers);
    let mut computers =
        match state
            .computers
            .list_nodes_with_presence(auth.user_id.0, req_dev.as_deref(), now_ms)
        {
            Ok(list) => list,
            Err(e) => return map_telegram_err(e),
        };
    let active_sessions = state.remote_sessions.list_active(&state, auth.user_id.0);
    if !active_sessions.is_empty() {
        for dto in &mut computers {
            let count = active_sessions
                .iter()
                .filter(|s| {
                    s.target_node_id == dto.node_id
                        || dto
                            .device_id
                            .as_deref()
                            .is_some_and(|did| !did.is_empty() && s.target_device_id == did)
                })
                .count();
            dto.active_session_count = count as u32;
        }
    }
    let pending_approvals = state
        .computers
        .pending_approvals_for_device(auth.user_id.0, req_dev.as_deref());

    (
        StatusCode::OK,
        Json(ComputerListResponse {
            computers,
            pending_approvals,
        }),
    )
        .into_response()
}

pub async fn computers_local_register(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<RegisterLocalComputerRequest>,
) -> Response {
    if req.device_id.trim().is_empty() {
        if let Some(hdr) = header_device_id(&headers) {
            req.device_id = hdr;
        }
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    match state
        .db
        .upsert_local_computer_node(auth.user_id.0, &req, now_ms)
    {
        Ok(dto) => (StatusCode::OK, Json(dto)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn computers_local_poll(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let Some(device_id) = header_device_id(&headers) else {
        return (
            StatusCode::OK,
            Json(Vec::<PendingComputerCommandDto>::new()),
        )
            .into_response();
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let _ = state
        .db
        .touch_local_device_heartbeat_by_device_id(auth.user_id.0, &device_id, now_ms);
    let pending = state
        .computers
        .poll_commands_for_device(auth.user_id.0, &device_id);
    (StatusCode::OK, Json(pending)).into_response()
}

pub async fn computers_command_approve(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(command_id): Path<String>,
    Json(body): Json<ApproveComputerCommandRequest>,
) -> Response {
    let approver_dev = auth
        .verified_device_id()
        .map(ToString::to_string)
        .or_else(|| header_device_id(&headers));
    match state.computers.approve_pending_command_by_device(
        auth.user_id.0,
        approver_dev.as_deref(),
        &command_id,
        body.approved,
    ) {
        Ok(dto) => {
            if body.approved {
                // Push over DERP for any passive listener without setting the 15s HTTP claim lease,
                // so the desktop host that just clicked Approve can immediately execute the returned
                // `PendingComputerCommandDto` without colliding against `COMMAND_CLAIM_LEASE_MS`.
                let _ = state.tailnet.dispatch_command_to_device(
                    auth.user_id.0,
                    &dto.target_device_id,
                    dto.clone(),
                );
            }
            (StatusCode::OK, Json(dto)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn computers_command_complete(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(command_id): Path<String>,
    Json(result): Json<RemoteComputerCommandResult>,
) -> Response {
    let completing_dev = auth
        .verified_device_id()
        .map(ToString::to_string)
        .or_else(|| header_device_id(&headers));
    match state.computers.complete_pending_command_from_device(
        auth.user_id.0,
        completing_dev.as_deref(),
        &command_id,
        result,
    ) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn computers_cloud_upsert(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpsertCloudComputerRequest>,
) -> Response {
    if let Some(bot_id) = req.bind_bot_id {
        if let Err(resp) = validate_target_bot_exists(&state, bot_id) {
            return resp;
        }
        if let Err(resp) = authorize_bot_computer_access(&state, auth.user_id, bot_id) {
            return resp;
        }
    }

    if matches!(
        req.auth_method,
        CloudAuthMethod::SshPassword | CloudAuthMethod::SshPrivateKey
    ) {
        let host = match validate_ssh_token("host", &req.host) {
            Ok(h) => h,
            Err(e) => return map_telegram_err(e),
        };
        let port = if req.port == 0 { 22 } else { req.port };
        if let Err(reason) =
            validate_ssh_host_port(&host, port, state.computers.ssrf_allow_private_nets()).await
        {
            return err_resp(
                StatusCode::FORBIDDEN,
                "ssrf_blocked",
                &format!("Cloud SSH target blocked by SSRF policy: {reason}"),
            );
        }
    }

    if req.verify_connection {
        if let Err(err) = state
            .computers
            .verify_cloud_request(auth.user_id.0, &req)
            .await
        {
            if matches!(err, TelegramError::PermissionDenied(_)) {
                return err_resp(StatusCode::FORBIDDEN, "ssrf_blocked", &err.to_string());
            }
            return err_resp(
                StatusCode::BAD_GATEWAY,
                "cloud_connection_failed",
                &err.to_string(),
            );
        }
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let req_dev = header_device_id(&headers);
    match state.db.upsert_cloud_computer_node(
        auth.user_id.0,
        &req,
        state.computers.master_key_bytes(),
        req_dev.as_deref(),
        now_ms,
    ) {
        Ok(dto) => (StatusCode::OK, Json(dto)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn computers_policy_patch(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(node_id): Path<String>,
    Json(req): Json<UpdateComputerPolicyRequest>,
) -> Response {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let req_dev = header_device_id(&headers);
    match state.db.update_computer_node_policy(
        auth.user_id.0,
        &node_id,
        &req,
        req_dev.as_deref(),
        now_ms,
    ) {
        Ok(Some(dto)) => {
            state.tailnet.broadcast_netmap_for_user(auth.user_id.0);
            (StatusCode::OK, Json(dto)).into_response()
        }
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Computer node not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn computers_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(node_id): Path<String>,
) -> Response {
    let now_ms = chrono::Utc::now().timestamp_millis();
    match state
        .db
        .delete_computer_node(auth.user_id.0, &node_id, now_ms)
    {
        Ok(true) => {
            state.tailnet.broadcast_netmap_for_user(auth.user_id.0);
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Ok(false) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Computer node not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn computers_test(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(node_id): Path<String>,
) -> Response {
    let hdr_dev = header_device_id(&headers);
    let sess_dev = auth.verified_device_id();
    let req = RemoteComputerCommandRequest {
        node_id,
        caller_device_id: hdr_dev.clone(),
        caller_bot_id: None,
        caller_label: format!("User {}", auth.user_id.0),
        operation: RemoteComputerOp::TestConnection,
    };
    match state
        .computers
        .execute_remote_command_with_verified_session(
            auth.user_id.0,
            req,
            hdr_dev.as_deref(),
            sess_dev,
        )
        .await
    {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(TelegramError::PermissionDenied(reason)) => (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "message": reason,
                "ok": false,
                "exit_code": 403,
                "stderr": reason,
            })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

fn enforce_assist_guest_op_permissions(
    op: &RemoteComputerOp,
    perms: &gpui_telegram_proto::remote_control_contracts::RemoteAssistPermissionsDto,
) -> std::result::Result<(), &'static str> {
    if matches!(op, RemoteComputerOp::PowerAction { .. }) {
        return Err("Remote assist guests are not permitted to execute host power actions");
    }
    if perms.view_only {
        let allowed_view_only = matches!(
            op,
            RemoteComputerOp::CaptureScreen
                | RemoteComputerOp::CaptureFrame { .. }
                | RemoteComputerOp::DisplayList
                | RemoteComputerOp::DisplaySwitch { .. }
                | RemoteComputerOp::GetSessionTelemetry
                | RemoteComputerOp::GetCapabilities
                | RemoteComputerOp::ListPresence
                | RemoteComputerOp::SetStreamConfig { .. }
                | RemoteComputerOp::TestConnection
        );
        if !allowed_view_only {
            return Err("Remote assist session is restricted to view-only mode by the host");
        }
        return Ok(());
    }
    match op {
        RemoteComputerOp::ClipboardGet
        | RemoteComputerOp::ClipboardSet { .. }
        | RemoteComputerOp::SyncClipboard { .. }
        | RemoteComputerOp::ClipboardRead { .. }
        | RemoteComputerOp::ClipboardWrite { .. }
            if !perms.allow_clipboard =>
        {
            Err("Clipboard synchronization is disabled for this remote assist session")
        }
        RemoteComputerOp::ReadFile { .. }
        | RemoteComputerOp::WriteFile { .. }
        | RemoteComputerOp::ListDir { .. }
        | RemoteComputerOp::FileChunkOp { .. }
        | RemoteComputerOp::FileTransferOp { .. }
            if !perms.allow_file_transfer =>
        {
            Err("File transfer is disabled for this remote assist session")
        }
        RemoteComputerOp::ShellExec { .. }
        | RemoteComputerOp::TerminalOp { .. }
        | RemoteComputerOp::TerminalStreamRead { .. }
            if !perms.allow_terminal =>
        {
            Err("Terminal execution is disabled for this remote assist session")
        }
        _ => Ok(()),
    }
}

fn map_exec_command_outcome(
    outcome: CoreResult<RemoteComputerCommandResult>,
) -> Response {
    match outcome {
        Ok(res)
            if !res.ok
                && res.exit_code == 503
                && res.stderr.contains("sandbox_isolation_unavailable") =>
        {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": "sandbox_isolation_unavailable",
                    "message": res.stderr,
                    "command_id": res.command_id,
                    "node_id": res.node_id,
                    "ok": false,
                    "exit_code": 503,
                    "stdout": "",
                    "stderr": res.stderr,
                    "entries": [],
                    "executed_by": res.executed_by,
                    "duration_ms": res.duration_ms,
                })),
            )
                .into_response()
        }
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(TelegramError::PermissionDenied(reason)) => (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "message": reason,
                "ok": false,
                "exit_code": 403,
                "stderr": reason,
            })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn computers_exec(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<RemoteComputerCommandRequest>,
) -> Response {
    let raw_token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if raw_token.is_empty() {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Missing Authorization Bearer token",
        );
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    if raw_token.starts_with("fbrelay_") {
        let rec = match state.db.verify_assist_relay_token_only(raw_token, now_ms) {
            Ok(Some(r)) => r,
            _ => {
                return err_resp(
                    StatusCode::UNAUTHORIZED,
                    "invalid_relay_token",
                    "Invalid, expired, or ended assist relay session",
                );
            }
        };
        if rec.consent_status != "approved" {
            return err_resp(
                StatusCode::FORBIDDEN,
                "host_consent_pending",
                "Host has not yet approved this remote assist session",
            );
        }
        if !req.node_id.trim().is_empty() && req.node_id.trim() != rec.target_node_id {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Assist relay token is strictly scoped to its authorized target device",
            );
        }
        let perms = serde_json::from_str::<
            gpui_telegram_proto::remote_control_contracts::RemoteAssistPermissionsDto,
        >(&rec.permissions_json)
        .unwrap_or_default();
        if let Err(reason) = enforce_assist_guest_op_permissions(&req.operation, &perms) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "forbidden",
                    "message": reason,
                    "ok": false,
                    "exit_code": 403,
                    "stderr": reason,
                })),
            )
                .into_response();
        }
        req.node_id = rec.target_node_id.clone();
        req.caller_device_id = Some(rec.controller_id.clone());
        req.caller_bot_id = None;
        if req.caller_label.trim().is_empty() {
            req.caller_label = rec.controller_name.clone();
        }
        let _ = state.db.update_remote_session_activity(
            &rec.session_id,
            Some(op_summary(&req.operation)),
            now_ms,
        );
        let outcome = state
            .computers
            .execute_remote_command_preauthorized(rec.owner_user_id, req, None)
            .await;
        return map_exec_command_outcome(outcome);
    }

    let (owner_user_id, sess_dev_owned) =
        match state.session_store.verify_token_with_status(raw_token) {
            Ok(crate::auth::session_store::TokenVerifyOutcome::Valid(rec)) => {
                let bound = (!rec.device_id.trim().is_empty())
                    .then(|| rec.device_id.trim().to_string());
                (rec.user_id, bound)
            }
            Ok(crate::auth::session_store::TokenVerifyOutcome::Rejected) => {
                return err_resp(
                    StatusCode::UNAUTHORIZED,
                    "unauthorized",
                    "Session token is invalid, expired, or revoked",
                );
            }
            Ok(crate::auth::session_store::TokenVerifyOutcome::NotFound) => {
                let Some(sess) = state.session_manager.verify_token(raw_token) else {
                    return err_resp(
                        StatusCode::UNAUTHORIZED,
                        "unauthorized",
                        "Invalid or expired Bearer token",
                    );
                };
                (sess.user_id.0, None)
            }
            Err(_) => {
                return err_resp(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "auth_store_unavailable",
                    "Authentication store temporarily unavailable",
                );
            }
        };

    let hdr_dev = header_device_id(&headers);
    let sess_dev = sess_dev_owned.as_deref();
    let outcome = state
        .computers
        .execute_remote_command_with_verified_session(
            owner_user_id,
            req,
            hdr_dev.as_deref(),
            sess_dev,
        )
        .await;
    map_exec_command_outcome(outcome)
}

pub async fn bot_computer_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<u64>,
) -> Response {
    let bot_user = match validate_target_bot_exists(&state, bot_id) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let owns_bot = match authorize_bot_computer_access(&state, auth.user_id, bot_id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if !owns_bot {
        return match state
            .db
            .get_bot_computer_profile_or_default(auth.user_id.0, bot_id)
        {
            Ok(profile) => (StatusCode::OK, Json(profile)).into_response(),
            Err(e) => map_telegram_err(e),
        };
    }
    match state.db.get_bot_computer_profile(auth.user_id.0, bot_id) {
        Ok(Some(mut profile)) => {
            if profile.persona_prompt.trim().is_empty() || profile.preferred_model.trim().is_empty()
            {
                let (fallback_sp, fallback_model, _) =
                    load_bot_persona_config(&state, UserId(bot_id));
                if profile.persona_prompt.trim().is_empty() {
                    if let Some(sp) = fallback_sp {
                        profile.persona_prompt = sp;
                    }
                }
                if profile.preferred_model.trim().is_empty() {
                    if let Some(m) = fallback_model {
                        profile.preferred_model = m;
                    }
                }
            }
            (StatusCode::OK, Json(profile)).into_response()
        }
        Ok(None) => {
            let mut profile = state
                .db
                .get_bot_computer_profile_or_default(auth.user_id.0, bot_id)
                .unwrap_or_default();
            let (fallback_sp, fallback_model, _) = load_bot_persona_config(&state, UserId(bot_id));
            if let Some(sp) = fallback_sp {
                profile.persona_prompt = sp;
            }
            if let Some(m) = fallback_model {
                profile.preferred_model = m;
            } else if let Ok(Some(reg)) = state.db.get_bot_by_user_id(bot_id as i64) {
                if !reg.preferred_model.trim().is_empty() {
                    profile.preferred_model = reg.preferred_model;
                }
            }
            let _ = bot_user;
            (StatusCode::OK, Json(profile)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn bot_computer_put(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<u64>,
    Json(req): Json<UpdateBotComputerRequest>,
) -> Response {
    let bot_user = match validate_target_bot_exists(&state, bot_id) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let owns_bot = match authorize_bot_computer_access(&state, auth.user_id, bot_id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let saved = match state
        .db
        .upsert_bot_computer_profile(auth.user_id.0, bot_id, &req, now_ms)
    {
        Ok(p) => p,
        Err(e) => return map_telegram_err(e),
    };

    if owns_bot && (req.persona_prompt.is_some() || req.preferred_model.is_some()) {
        let (existing_persona, existing_model, existing_welcome) =
            load_bot_persona_config(&state, UserId(bot_id));
        let model_opt = if req.preferred_model.is_some() {
            (!saved.preferred_model.trim().is_empty()).then_some(saved.preferred_model.as_str())
        } else {
            existing_model.as_deref()
        };
        let persona_opt = if req.persona_prompt.is_some() {
            Some(saved.persona_prompt.as_str())
        } else {
            existing_persona.as_deref()
        };
        if req.persona_prompt.is_some() {
            let _ = state
                .db
                .sync_bot_ai_persona(bot_id, &saved.persona_prompt, now_ms);
        }
        let bot_key = bot_id.to_string();
        if let Ok(Some(existing_soul_raw)) =
            state.fabushi_core().store().kv_get("bot_soul", &bot_key)
        {
            let mut soul_obj = serde_json::from_str::<serde_json::Value>(&existing_soul_raw)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            soul_obj.insert("bot_id".to_string(), json!(bot_id));
            if req.persona_prompt.is_some() {
                soul_obj.insert("system_prompt".to_string(), json!(saved.persona_prompt));
                soul_obj.insert("content".to_string(), json!(saved.persona_prompt));
            }
            if req.preferred_model.is_some() {
                match model_opt {
                    Some(m) => {
                        soul_obj.insert("model".to_string(), json!(m));
                    }
                    None => {
                        soul_obj.remove("model");
                    }
                }
            }
            soul_obj.insert("updated_at_ms".to_string(), json!(now_ms));
            if let Ok(raw) = serde_json::to_string(&serde_json::Value::Object(soul_obj)) {
                let _ = state
                    .fabushi_core()
                    .store()
                    .kv_set("bot_soul", &bot_key, &raw);
            }
        }
        if req.preferred_model.is_some() {
            let _ = state.db.update_bot_fabushi_fields(
                bot_id as i64,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(saved.preferred_model.as_str()),
                None,
                None,
                None,
            );
            let _ = state.fabushi_bots.update_bot(
                bot_id as i64,
                gpui_telegram_agent::fabushi_bot::FabushiBotPatch {
                    preferred_model: Some(saved.preferred_model.clone()),
                    ..Default::default()
                },
            );
        }
        let display_name = if !bot_user.first_name.trim().is_empty() {
            bot_user.first_name.clone()
        } else {
            bot_user
                .username
                .clone()
                .unwrap_or_else(|| format!("Bot {bot_id}"))
        };
        save_bot_persona_kv(
            &state,
            UserId(bot_id),
            None,
            &display_name,
            persona_opt,
            persona_opt,
            model_opt,
            existing_welcome.as_deref(),
        );
    }

    (StatusCode::OK, Json(saved)).into_response()
}

pub async fn computer_agent_exec(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<AgentExecWireRequest>,
) -> Response {
    let Some(expected_token) = state.computers.effective_agent_exec_token() else {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "agent_token_unconfigured",
            "Computer HTTP agent execution token is not configured",
        );
    };

    let provided_token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");

    let matches = !provided_token.is_empty()
        && provided_token.as_bytes().len() == expected_token.as_bytes().len()
        && provided_token
            .as_bytes()
            .ct_eq(expected_token.as_bytes())
            .into();

    if !matches {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Invalid or missing Bearer token for computer-agent/exec",
        );
    }

    let (op, workdir, node_id, command_id) = match payload {
        AgentExecWireRequest::Wrapped {
            operation,
            workdir,
            node_id,
            command_id,
        } => (
            operation,
            workdir.filter(|s| !s.trim().is_empty()).map(PathBuf::from),
            node_id.unwrap_or_else(|| "cloud:agent".to_string()),
            command_id.unwrap_or_else(|| format!("agent:{}", uuid::Uuid::new_v4())),
        ),
        AgentExecWireRequest::Direct(operation) => (
            operation,
            None,
            "cloud:agent".to_string(),
            format!("agent:{}", uuid::Uuid::new_v4()),
        ),
    };

    let res = execute_local_fs_and_shell_op(
        &node_id,
        &command_id,
        &op,
        workdir.as_deref(),
        false,
        true,
        "computer_agent_http",
    )
    .await;

    (StatusCode::OK, Json(res)).into_response()
}

// ============================================================================
// Fabushi Computer-Use 3.0 Fusion HTTP Route Handlers
// ============================================================================

#[derive(Debug, Default, Deserialize)]
pub struct FusionStateQuery {
    #[serde(default)]
    pub session_id: Option<String>,
}

fn normalize_fusion_session_ids(user_id: u64, raw_sid: Option<&str>) -> (String, String) {
    let public_sid = raw_sid
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string();
    let scoped_sid = format!("u{user_id}:{public_sid}");
    (public_sid, scoped_sid)
}

fn fusion_mode_from_dto(dto: CuaInteractionModeDto) -> CuaInteractionMode {
    match dto {
        CuaInteractionModeDto::DryRun => CuaInteractionMode::DryRun,
        CuaInteractionModeDto::Background => CuaInteractionMode::Background,
        CuaInteractionModeDto::Drive => CuaInteractionMode::Drive,
        CuaInteractionModeDto::Guide => CuaInteractionMode::Guide,
    }
}

fn fusion_mode_to_dto(mode: CuaInteractionMode) -> CuaInteractionModeDto {
    match mode {
        CuaInteractionMode::DryRun => CuaInteractionModeDto::DryRun,
        CuaInteractionMode::Background => CuaInteractionModeDto::Background,
        CuaInteractionMode::Drive => CuaInteractionModeDto::Drive,
        CuaInteractionMode::Guide => CuaInteractionModeDto::Guide,
    }
}

fn fusion_scope_from_dto(dto: CapturePrivacyScopeDto) -> CapturePrivacyScope {
    match dto {
        CapturePrivacyScopeDto::Screen => CapturePrivacyScope::Screen,
        CapturePrivacyScopeDto::AppPrivate {
            pid,
            process_start_time_us,
            app_name,
        } => CapturePrivacyScope::AppPrivate {
            pid,
            process_start_time_us,
            app_name,
        },
    }
}

fn fusion_scope_to_dto(scope: CapturePrivacyScope) -> CapturePrivacyScopeDto {
    match scope {
        CapturePrivacyScope::Screen => CapturePrivacyScopeDto::Screen,
        CapturePrivacyScope::AppPrivate {
            pid,
            process_start_time_us,
            app_name,
        } => CapturePrivacyScopeDto::AppPrivate {
            pid,
            process_start_time_us,
            app_name,
        },
    }
}

fn fusion_draw_item_to_dto(item: &DrawBoardItem) -> CuaDrawItemDto {
    let color_hex = item
        .spec
        .options
        .color
        .as_deref()
        .and_then(|raw| parse_draw_color(raw).ok())
        .map(|(_, c)| format!("#{:02X}{:02X}{:02X}{:02X}", c.r, c.g, c.b, c.a))
        .unwrap_or_else(|| "#FF9500FF".to_string());
    let (label, text) = if item.spec.verb.takes_label() {
        (item.spec.text.clone(), None)
    } else if item.spec.verb.needs_text() {
        (None, item.spec.text.clone())
    } else {
        (None, item.spec.text.clone())
    };
    CuaDrawItemDto {
        id: item
            .spec
            .options
            .id
            .clone()
            .unwrap_or_else(|| item.item_id.clone()),
        verb: item.spec.verb.as_str().to_string(),
        label,
        text,
        color_hex,
        keep: item.is_kept(),
        element_index: item.spec.element,
        x: item.bounds[0],
        y: item.bounds[1],
        width: item.bounds[2],
        height: item.bounds[3],
        brand_header: item.brand_header.clone(),
        brand_mark: item.brand_mark.clone(),
        expires_at_ms: item.expires_at_ms,
    }
}

fn fusion_clock_sample_to_dto(sample: &CuaClockSample) -> CuaSixClocksDto {
    let clocks = sample.clocks();
    CuaSixClocksDto {
        turn_id: clocks.cmd_id,
        observation_ms: clocks.observation_ms,
        transport_ms: clocks.transport_ms,
        inference_ms: clocks.inference_ms,
        line_ms: clocks.line_ms,
        dispatch_ms: clocks.dispatch_ms,
        app_response_ms: clocks.app_response_ms,
        feedback_ms: clocks.feedback_ms,
        confirm_wait_ms: clocks.confirm_wait_ms,
        total_ms: clocks.total_ms,
    }
}

fn build_fusion_state_dto(
    service: &ComputerControlService,
    scoped_sid: &str,
    public_sid: &str,
    now_ms: u64,
) -> CuaFusionStateDto {
    let controller = service.fusion_controller();
    let snap = controller.mode_snapshot(scoped_sid);
    let active_drawings = controller
        .draw_items(scoped_sid, now_ms)
        .iter()
        .map(fusion_draw_item_to_dto)
        .collect();
    let recent_clocks = controller
        .clock_history(scoped_sid)
        .iter()
        .map(fusion_clock_sample_to_dto)
        .collect();
    let pointer_tolerance = service.fusion_pointer_tolerance(scoped_sid);
    CuaFusionStateDto {
        session_id: public_sid.to_string(),
        mode: fusion_mode_to_dto(snap.mode),
        drive_consent: snap.drive_consent,
        capture_scope: fusion_scope_to_dto(snap.capture_scope),
        pointer_tolerance,
        draw_visible: snap.draw_visible,
        consented_vendors: snap.consented_vendors,
        active_drawings,
        recent_clocks,
        private_guard_tripped: snap.private_guard_tripped,
        repeat_strikes: snap.repeat_strikes,
    }
}

/// `GET /api/v1/fabushi/computers/fusion/state?session_id=...` (and `/api/v1/computers/fusion/state`).
pub async fn computers_fusion_state(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<FusionStateQuery>,
) -> Response {
    let (public_sid, scoped_sid) =
        normalize_fusion_session_ids(auth.user_id.0, query.session_id.as_deref());
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let dto = build_fusion_state_dto(&state.computers, &scoped_sid, &public_sid, now_ms);
    (StatusCode::OK, Json(dto)).into_response()
}

/// `POST /api/v1/fabushi/computers/fusion/mode` (and `/api/v1/computers/fusion/mode`).
pub async fn computers_fusion_mode(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CuaModeUpdateRequestDto>,
) -> Response {
    let (public_sid, scoped_sid) =
        normalize_fusion_session_ids(auth.user_id.0, Some(req.session_id.as_str()));
    let controller = state.computers.fusion_controller();

    if req.drive_consent == Some(false) && req.mode.is_none() {
        let _ = controller.revoke_drive_consent(&scoped_sid);
    }

    if req.mode.is_some() || req.capture_scope.is_some() || req.drive_consent == Some(true) {
        let target_mode = match req.mode {
            Some(m) => fusion_mode_from_dto(m),
            None => controller.mode_snapshot(&scoped_sid).mode,
        };
        if let Err(err) = controller.set_mode(
            &scoped_sid,
            target_mode,
            req.drive_consent,
            req.capture_scope.map(fusion_scope_from_dto),
        ) {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_mode_transition",
                &err.to_string(),
            );
        }
    }

    if let Some(visible) = req.draw_visible {
        let _ = controller.set_draw_visible(&scoped_sid, visible);
    }
    if let Some(grant) = req.vendor_disclosure_grant {
        let vendor = grant.vendor.trim();
        if vendor.is_empty() {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_vendor_disclosure",
                "vendor_disclosure_grant.vendor must be non-empty",
            );
        }
        let _ = controller.set_vendor_disclosure(&scoped_sid, vendor, grant.consented);
    }
    if let Some(tolerance) = req.pointer_tolerance {
        state
            .computers
            .set_fusion_pointer_tolerance(&scoped_sid, tolerance);
    }

    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let dto = build_fusion_state_dto(&state.computers, &scoped_sid, &public_sid, now_ms);
    (StatusCode::OK, Json(dto)).into_response()
}

/// `POST /api/v1/fabushi/computers/fusion/draw` (and `/api/v1/computers/fusion/draw`).
pub async fn computers_fusion_draw(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CuaDrawRequestDto>,
) -> Response {
    let (public_sid, scoped_sid) =
        normalize_fusion_session_ids(auth.user_id.0, Some(req.session_id.as_str()));
    let controller = state.computers.fusion_controller();
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;

    if let Some(visible) = req.draw_visible {
        let _ = controller.set_draw_visible(&scoped_sid, visible);
    }
    if req.clear {
        controller.clear_drawings(&scoped_sid);
    }
    if let Some(line) = req.line.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Err(err) = controller.apply_draw_line(&scoped_sid, line, &[], now_ms) {
            return err_resp(StatusCode::BAD_REQUEST, err.error_code(), &err.to_string());
        }
    }

    let dto = build_fusion_state_dto(&state.computers, &scoped_sid, &public_sid, now_ms);
    (StatusCode::OK, Json(dto)).into_response()
}

/// `POST /api/v1/fabushi/computers/fusion/instant` (and `/api/v1/computers/fusion/instant`).
pub async fn computers_fusion_instant(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CuaInstantRequestDto>,
) -> Response {
    let (_public_sid, scoped_sid) =
        normalize_fusion_session_ids(auth.user_id.0, Some(req.session_id.as_str()));
    let controller = state.computers.fusion_controller();
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;

    let pointer = req
        .pointer_x
        .zip(req.pointer_y)
        .map(|(x, y)| InstantPointer {
            x: x.round() as i32,
            y: y.round() as i32,
        });
    let frame = InstantFrameSize {
        width: req.frame_width.unwrap_or(0),
        height: req.frame_height.unwrap_or(0),
    };

    let Some(plan) = controller.try_instant_command(
        &scoped_sid,
        &req.text,
        std::env::consts::OS,
        pointer,
        frame,
        now_ms,
    ) else {
        return (StatusCode::OK, Json(CuaInstantResponseDto::default())).into_response();
    };

    let (verb, text_payload, shortcut): (&str, Option<&str>, Option<String>) = match &plan.kind {
        InstantIntentKind::Scroll { .. } | InstantIntentKind::RepeatScroll { .. } => {
            ("scroll", None, None)
        }
        InstantIntentKind::Press { keys } => ("press", None, Some(keys.join("+"))),
        InstantIntentKind::Click { count, .. } => {
            (if *count == 2 { "double" } else { "click" }, None, None)
        }
        InstantIntentKind::Type { text } => ("type", Some(text.as_str()), None),
        InstantIntentKind::Open { target } => ("open", Some(target.as_str()), None),
    };

    if let Err(err) = controller.begin_turn(&scoped_sid) {
        return (
            StatusCode::OK,
            Json(CuaInstantResponseDto {
                matched: true,
                action_summary: Some(plan.summary),
                verb: Some(verb.to_string()),
                requires_confirmation: false,
                refused_reason: Some(err.to_string()),
            }),
        )
            .into_response();
    }

    let decision = controller.preflight_action(
        &scoped_sid,
        "computer_instant",
        Some(verb),
        text_payload,
        shortcut.as_deref(),
        req.pointer_x.zip(req.pointer_y),
        None,
        None,
        now_ms,
    );
    controller.end_turn(&scoped_sid);

    let resp = match decision {
        CuaFusionPreflightDecision::Allow => CuaInstantResponseDto {
            matched: true,
            action_summary: Some(plan.summary),
            verb: Some(verb.to_string()),
            requires_confirmation: false,
            refused_reason: None,
        },
        CuaFusionPreflightDecision::RequireConfirmation { reason, .. } => CuaInstantResponseDto {
            matched: true,
            action_summary: Some(plan.summary),
            verb: Some(verb.to_string()),
            requires_confirmation: true,
            refused_reason: Some(reason),
        },
        CuaFusionPreflightDecision::Refuse { code, message, .. } => CuaInstantResponseDto {
            matched: true,
            action_summary: Some(plan.summary),
            verb: Some(verb.to_string()),
            requires_confirmation: false,
            refused_reason: Some(format!("{code}: {message}")),
        },
    };

    (StatusCode::OK, Json(resp)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session_manager::hash_password;
    use crate::config::ServerConfig;
    use crate::server::{AppState, build_router_with_state};
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::Value;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    fn make_test_state() -> (Arc<AppState>, TempDirGuard) {
        let media_guard = TempDirGuard::create("gpui-test-media").expect("media temp");
        let mut cfg = ServerConfig::default();
        cfg.database_url = ":memory:".to_string();
        cfg.media_storage_path = media_guard.path().to_string_lossy().to_string();
        let db = Arc::new(ServerDatabase::open_in_memory().expect("db"));
        let state = Arc::new(AppState::with_db(cfg, db));
        (state, media_guard)
    }

    fn seed_user_and_token(
        state: &AppState,
        user_id: u64,
        is_bot: bool,
        device_id: &str,
    ) -> String {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let rec = UserRecord {
            user_id: UserId(user_id),
            username: Some(format!("user_{user_id}")),
            phone: Some(format!("+1555000{user_id:04}")),
            first_name: format!("User {user_id}"),
            last_name: None,
            bio: None,
            password_hash: Some(hash_password("pw123").expect("hash")),
            is_bot,
            is_verified: false,
            is_support: false,
            is_scam: false,
            is_fake: false,
            profile_photo_file_id: None,
            account_generation: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        state.db.create_user(&rec).expect("create user");
        let (_sess, raw_token) = state.session_manager.create_session(
            UserId(user_id),
            device_id,
            chrono::Duration::days(7),
        );
        raw_token
    }

    async fn json_request(
        app: &axum::Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        device_id: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            builder = builder.header(axum::http::header::AUTHORIZATION, format!("Bearer {t}"));
        }
        if let Some(d) = device_id {
            builder = builder.header("X-Device-Id", d);
        }
        let body_bytes = if let Some(b) = body {
            builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        } else {
            Body::empty()
        };
        let resp = app
            .clone()
            .oneshot(builder.body(body_bytes).expect("request"))
            .await
            .expect("oneshot");
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 32 * 1024 * 1024)
            .await
            .expect("bytes");
        let val = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        (status, val)
    }

    #[tokio::test]
    async fn test_sandbox_execution_and_path_containment() {
        let (state, _media_guard) = make_test_state();
        let token = seed_user_and_token(&state, 2002, false, "dev-2");
        let app = build_router_with_state(state.clone());
        let sandbox_dir = std::env::temp_dir().join("gpui_sandbox_2002");

        // Traversal outside sandbox is blocked cleanly.
        let (st, val) = json_request(
            &app,
            "POST",
            "/api/v1/computers/exec",
            Some(&token),
            Some("dev-2"),
            Some(json!(RemoteComputerCommandRequest {
                node_id: DEFAULT_SANDBOX_NODE_ID.to_string(),
                caller_device_id: Some("dev-2".to_string()),
                caller_bot_id: None,
                caller_label: "User".to_string(),
                operation: RemoteComputerOp::ReadFile {
                    path: "../../etc/passwd".to_string(),
                    max_bytes: Some(128),
                },
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let blocked: RemoteComputerCommandResult = serde_json::from_value(val).expect("res");
        assert!(!blocked.ok);
        assert_eq!(blocked.exit_code, 403);

        // Write, read, list, shell_exec, capture_screen in sandbox succeed.
        let (_, wval) = json_request(
            &app,
            "POST",
            "/api/v1/computers/exec",
            Some(&token),
            Some("dev-2"),
            Some(json!(RemoteComputerCommandRequest {
                node_id: DEFAULT_SANDBOX_NODE_ID.to_string(),
                caller_device_id: Some("dev-2".to_string()),
                caller_bot_id: None,
                caller_label: "User".to_string(),
                operation: RemoteComputerOp::WriteFile {
                    path: "notes/hello.txt".to_string(),
                    content: "sandbox ok".to_string(),
                    create_dirs: true,
                },
            })),
        )
        .await;
        assert!(
            serde_json::from_value::<RemoteComputerCommandResult>(wval)
                .unwrap()
                .ok
        );

        let (_, rval) = json_request(
            &app,
            "POST",
            "/api/v1/computers/exec",
            Some(&token),
            Some("dev-2"),
            Some(json!(RemoteComputerCommandRequest {
                node_id: DEFAULT_SANDBOX_NODE_ID.to_string(),
                caller_device_id: Some("dev-2".to_string()),
                caller_bot_id: None,
                caller_label: "User".to_string(),
                operation: RemoteComputerOp::ReadFile {
                    path: "notes/hello.txt".to_string(),
                    max_bytes: None,
                },
            })),
        )
        .await;
        let read_res: RemoteComputerCommandResult = serde_json::from_value(rval).unwrap();
        assert!(read_res.ok);
        assert_eq!(read_res.stdout, "sandbox ok");

        let (_, sval) = json_request(
            &app,
            "POST",
            "/api/v1/computers/exec",
            Some(&token),
            Some("dev-2"),
            Some(json!(RemoteComputerCommandRequest {
                node_id: DEFAULT_SANDBOX_NODE_ID.to_string(),
                caller_device_id: Some("dev-2".to_string()),
                caller_bot_id: None,
                caller_label: "User".to_string(),
                operation: RemoteComputerOp::CaptureScreen,
            })),
        )
        .await;
        let screen_res: RemoteComputerCommandResult = serde_json::from_value(sval).unwrap();
        assert!(screen_res.ok);
        assert!(
            screen_res
                .frame_data_url
                .as_deref()
                .is_some_and(|u| u.starts_with("data:image/png;base64,"))
        );

        let _ = std::fs::remove_dir_all(&sandbox_dir);
    }

    #[tokio::test]
    async fn test_cloud_agent_http_dispatch_and_bot_profile_binding() {
        let (state, _media_guard) = make_test_state();
        state
            .computers
            .set_agent_exec_token(Some("agent-secret-token-xyz".to_string()));
        let token = seed_user_and_token(&state, 3003, false, "dev-3");
        let _bot = seed_user_and_token(&state, 8801, true, "bot-dev");
        let app = build_router_with_state(state.clone());

        // Verify /api/v1/computer-agent/exec rejects unauthenticated callers.
        let (unauth_st, _) = json_request(
            &app,
            "POST",
            "/api/v1/computer-agent/exec",
            Some("wrong-token"),
            None,
            Some(json!(RemoteComputerOp::TestConnection)),
        )
        .await;
        assert_eq!(unauth_st, StatusCode::UNAUTHORIZED);

        // Bind TCP listener serving the real router for CloudServer AgentHttpToken verification.
        state.computers.set_ssrf_allow_private_nets(true);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let srv_app = app.clone();
        let srv_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, srv_app).await;
        });

        let workdir_guard = TempDirGuard::create("gpui-cloud-agent-test").expect("temp");
        let workdir_str = workdir_guard.path().to_string_lossy().to_string();

        let (cst, cval) = json_request(
            &app,
            "POST",
            "/api/v1/computers/cloud",
            Some(&token),
            Some("dev-3"),
            Some(json!(UpsertCloudComputerRequest {
                node_id: None,
                display_name: "HTTP Cloud Agent".to_string(),
                host: "127.0.0.1".to_string(),
                port: addr.port(),
                username: "root".to_string(),
                auth_method: CloudAuthMethod::AgentHttpToken,
                secret: Some("agent-secret-token-xyz".to_string()),
                agent_endpoint_url: Some(format!("http://{addr}/api/v1/computer-agent/exec")),
                workdir: Some(workdir_str),
                bind_bot_id: Some(8801),
                verify_connection: true,
            })),
        )
        .await;
        assert_eq!(cst, StatusCode::OK, "cloud upsert failed: {cval}");
        let cloud_dto: ComputerNodeDto = serde_json::from_value(cval).expect("cloud dto");
        assert!(cloud_dto.has_saved_credential);
        assert_eq!(cloud_dto.bound_bot_ids, vec![8801]);

        // Bot executes command via ComputerCloudProvider without specifying node_id (uses bound node).
        let exec_out = state
            .computers
            .execute_on_computer(
                3003,
                AgentComputerExecInput {
                    node_id: None,
                    caller_bot_id: Some(8801),
                    op: "shell_exec".to_string(),
                    command: Some("printf 'from-cloud-agent'".to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("exec");
        assert!(exec_out.ok);
        assert_eq!(exec_out.node_id, cloud_dto.node_id);
        assert_eq!(exec_out.stdout, "from-cloud-agent");

        // Bot computer PUT updates persona + preferred_model and syncs into load_bot_persona_config.
        let (bst, bval) = json_request(
            &app,
            "PUT",
            "/api/v1/bots/8801/computer",
            Some(&token),
            None,
            Some(json!(UpdateBotComputerRequest {
                bound_node_id: Some(cloud_dto.node_id.clone()),
                persona_prompt: Some("You manage cloud Linux hosts safely.".to_string()),
                preferred_model: Some("gpt-5-mini".to_string()),
                ..Default::default()
            })),
        )
        .await;
        assert_eq!(bst, StatusCode::OK);
        let profile: BotComputerProfileDto = serde_json::from_value(bval).expect("profile");
        assert_eq!(profile.preferred_model, "gpt-5-mini");

        // For unowned non-official bots, PUT /computer writes strictly to per-user bot_computer_configs
        // without mutating global load_bot_persona_config, and isolates across users.
        let (loaded_sp, loaded_model, _) = load_bot_persona_config(&state, UserId(8801));
        assert_ne!(
            loaded_sp.as_deref(),
            Some("You manage cloud Linux hosts safely.")
        );
        assert_ne!(loaded_model.as_deref(), Some("gpt-5-mini"));

        let (get_bst, get_bval) = json_request(
            &app,
            "GET",
            "/api/v1/bots/8801/computer",
            Some(&token),
            None,
            None,
        )
        .await;
        assert_eq!(get_bst, StatusCode::OK);
        let fetched_profile: BotComputerProfileDto =
            serde_json::from_value(get_bval).expect("get bot computer");
        assert_eq!(
            fetched_profile.bound_node_id.as_deref(),
            Some(cloud_dto.node_id.as_str())
        );
        assert_eq!(
            fetched_profile.persona_prompt,
            "You manage cloud Linux hosts safely."
        );
        assert_eq!(fetched_profile.preferred_model, "gpt-5-mini");

        let token_other = seed_user_and_token(&state, 3004, false, "dev-4");
        let (other_st, other_val) = json_request(
            &app,
            "GET",
            "/api/v1/bots/8801/computer",
            Some(&token_other),
            None,
            None,
        )
        .await;
        assert_eq!(other_st, StatusCode::OK);
        let other_profile: BotComputerProfileDto =
            serde_json::from_value(other_val).expect("get bot computer for other user");
        assert!(other_profile.persona_prompt.trim().is_empty());
        assert!(other_profile.preferred_model.trim().is_empty());
        assert_eq!(other_profile.bound_node_id, None);

        let (test_st, test_val) = json_request(
            &app,
            "POST",
            &format!("/api/v1/computers/{}/test", cloud_dto.node_id),
            Some(&token),
            Some("dev-3"),
            Some(json!({})),
        )
        .await;
        assert_eq!(test_st, StatusCode::OK);
        assert!(
            serde_json::from_value::<RemoteComputerCommandResult>(test_val)
                .unwrap()
                .ok
        );

        let (ctx_prompt, ctx_model) =
            enrich_bot_turn_prompt_and_model(&state, 3003, Some(8801), None, None, None);
        let ctx_text = ctx_prompt.expect("context");
        assert!(ctx_text.contains("[Computer & Cloud Server Context]"));
        assert!(ctx_text.contains(&cloud_dto.node_id));
        assert!(!ctx_text.contains("agent-secret-token-xyz"));
        assert_eq!(ctx_model.as_deref(), Some("gpt-5-mini"));

        // Verify /api/v1/hermes/turns injects ComputerCloudProvider + ToolsetPreset::HermesTelegram.
        let (ht_st, ht_val) = json_request(
            &app,
            "POST",
            "/api/v1/hermes/turns",
            Some(&token),
            None,
            Some(json!({ "bot_id": "8801", "prompt": "列出我有哪些电脑和云服务器" })),
        )
        .await;
        assert_eq!(ht_st, StatusCode::OK, "hermes turn failed: {ht_val}");
        let ht_text = ht_val.to_string();
        assert!(
            ht_text.contains(&cloud_dto.node_id) || ht_text.contains("HTTP Cloud Agent"),
            "expected computer_list result in turn output: {ht_val}"
        );

        let (del_st, _) = json_request(
            &app,
            "DELETE",
            &format!("/api/v1/computers/{}", cloud_dto.node_id),
            Some(&token),
            None,
            None,
        )
        .await;
        assert_eq!(del_st, StatusCode::OK);

        let (get_after_del_st, get_after_del_val) = json_request(
            &app,
            "GET",
            "/api/v1/bots/8801/computer",
            Some(&token),
            None,
            None,
        )
        .await;
        assert_eq!(get_after_del_st, StatusCode::OK);
        let cleared_profile: BotComputerProfileDto =
            serde_json::from_value(get_after_del_val).unwrap();
        assert_eq!(cleared_profile.bound_node_id, None);

        // Verify ComputerCloudProvider::configure_cloud_server verifies connection BEFORE persisting.
        let bad_secret = "bad-unverified-token-999";
        let bad_cfg_err = state
            .computers
            .configure_cloud_server(
                3003,
                Some(8801),
                AgentCloudServerConfigInput {
                    node_id: None,
                    display_name: "Unverified Cloud".to_string(),
                    host: "127.0.0.1".to_string(),
                    port: addr.port(),
                    username: "root".to_string(),
                    auth_method: "agent_http_token".to_string(),
                    secret: bad_secret.to_string(),
                    agent_endpoint_url: Some(format!("http://{addr}/api/v1/computer-agent/exec")),
                    workdir: None,
                    bind_to_bot: true,
                },
            )
            .await
            .expect_err("wrong agent token must fail verification");
        assert!(!bad_cfg_err.to_string().contains(bad_secret));
        let nodes_after_fail = state
            .db
            .list_computer_nodes(3003, None, chrono::Utc::now().timestamp_millis())
            .expect("list");
        assert!(
            !nodes_after_fail
                .iter()
                .any(|n| n.display_name == "Unverified Cloud")
        );

        let verified_summary = state
            .computers
            .configure_cloud_server(
                3003,
                Some(8801),
                AgentCloudServerConfigInput {
                    node_id: None,
                    display_name: "AI Verified Cloud".to_string(),
                    host: "127.0.0.1".to_string(),
                    port: addr.port(),
                    username: "root".to_string(),
                    auth_method: "agent_http_token".to_string(),
                    secret: "agent-secret-token-xyz".to_string(),
                    agent_endpoint_url: Some(format!("http://{addr}/api/v1/computer-agent/exec")),
                    workdir: None,
                    bind_to_bot: true,
                },
            )
            .await
            .expect("verified cloud config succeeds");
        assert!(verified_summary.bound_to_this_bot);
        assert!(verified_summary.online);

        srv_handle.abort();
    }

    #[test]
    fn test_sandbox_runner_bwrap_lib64_and_nsjail_chroot_fail_closed() {
        let cwd = StdPath::new("/tmp/fabushi-ws");

        let no_backend = build_sandbox_isolated_shell_cmd_with_env("echo hi", Some(cwd), None, None);
        assert!(no_backend.is_err());

        let bwrap_cmd = build_sandbox_isolated_shell_cmd_with_env("echo hi", Some(cwd), Some("bwrap"), None)
            .expect("bwrap should build");
        let bwrap_args: Vec<String> = bwrap_cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        let has_lib64_ro_bind_try = bwrap_args
            .windows(3)
            .any(|w| w == ["--ro-bind-try", "/lib64", "/lib64"]);
        assert!(
            has_lib64_ro_bind_try,
            "bwrap must include --ro-bind-try /lib64 /lib64, got: {bwrap_args:?}"
        );

        let nsjail_missing_chroot =
            build_sandbox_isolated_shell_cmd_with_env("echo hi", Some(cwd), Some("nsjail"), None);
        assert!(
            nsjail_missing_chroot.is_err(),
            "nsjail without FABUSHI_NSJAIL_CHROOT must fail closed"
        );

        let nsjail_root_chroot = build_sandbox_isolated_shell_cmd_with_env(
            "echo hi",
            Some(cwd),
            Some("/usr/bin/nsjail"),
            Some("/"),
        );
        assert!(
            nsjail_root_chroot.is_err(),
            "nsjail with FABUSHI_NSJAIL_CHROOT=/ must fail closed"
        );

        let nsjail_ok = build_sandbox_isolated_shell_cmd_with_env(
            "echo hi",
            Some(cwd),
            Some("nsjail"),
            Some("/srv/fabushi-rootfs"),
        )
        .expect("nsjail with explicit chroot should build");
        let nsjail_args: Vec<String> = nsjail_ok
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(
            nsjail_args
                .windows(2)
                .any(|w| w == ["--chroot", "/srv/fabushi-rootfs"]),
            "nsjail must pass --chroot <rootfs>, got: {nsjail_args:?}"
        );
        assert!(
            nsjail_args
                .windows(2)
                .any(|w| w == ["--cwd", "/workspace"]),
            "nsjail must bind workspace and set --cwd /workspace, got: {nsjail_args:?}"
        );
    }

    #[test]
    fn cua_v2_ops_allow_read_only_policy_and_agent_mapping() {
        let node = ComputerNodeDto {
            node_id: "local:mac-1".to_string(),
            owner_user_id: 1,
            kind: ComputerNodeKind::LocalDevice,
            run_policy: ComputerRunPolicy::AllowReadOnly,
            online: true,
            ..Default::default()
        };

        let read_only_ops = vec![
            RemoteComputerOp::GetCapabilities,
            RemoteComputerOp::ListApps,
            RemoteComputerOp::ListWindows { pid: Some(42) },
            RemoteComputerOp::GetWindowState {
                session_id: Some("s1".into()),
                pid: 42,
                window_id: Some(7),
                max_depth: Some(6),
                include_screenshot: Some(false),
                capture_mode: None,
                crop_bounds: None,
                since: None,
                query: None,
                tree_format: None,
                include_accessibility_tree: None,
                max_image_dimension: None,
            },
            RemoteComputerOp::ClipboardRead { include_text: true },
            RemoteComputerOp::VerifyState {
                session_id: Some("s1".into()),
                pid: 42,
                window_id: 7,
                predicates: vec![StatePredicateDto::default()],
                timeout_ms: Some(1000),
                stable_samples: Some(2),
                include_screenshot: Some(false),
            },
            RemoteComputerOp::ListPresence,
        ];
        for op in &read_only_ops {
            assert_eq!(
                evaluate_node_authorization(&node, None, Some(100), op, false, None),
                Ok(false),
                "read-only op {} must be allowed without approval under AllowReadOnly",
                op_summary(op)
            );
        }

        let mutating_ops = vec![
            RemoteComputerOp::TargetedAction {
                session_id: Some("s1".into()),
                target: ActionTarget::Window {
                    pid: 42,
                    window_id: 7,
                },
                delivery: InputDeliveryMode::Background,
                action: "press".into(),
                element_token: Some("s00000001:0".into()),
                x: None,
                y: None,
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: None,
                key: None,
                modifiers: Vec::new(),
                expected_frame_id: Some(1),
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            },
            RemoteComputerOp::InvokeMenu {
                session_id: Some("s1".into()),
                pid: 42,
                window_id: Some(7),
                path: vec!["File".into(), "Save".into()],
                delivery: InputDeliveryMode::Auto,
            },
            RemoteComputerOp::WindowManage {
                session_id: Some("s1".into()),
                pid: 42,
                window_id: 7,
                op: "minimize".into(),
                x: None,
                y: None,
                width: None,
                height: None,
            },
            RemoteComputerOp::LaunchApp {
                target: "Notes".into(),
                args: Vec::new(),
                urls: Vec::new(),
            },
            RemoteComputerOp::KillApp {
                pid: Some(42),
                bundle_id: None,
            },
            RemoteComputerOp::ClipboardWrite {
                text: Some("hello".into()),
                image_path: None,
                file_path: None,
            },
        ];
        for mutating in &mutating_ops {
            assert_eq!(
                evaluate_node_authorization(&node, None, Some(100), mutating, false, None),
                Ok(true),
                "mutating op {} MUST require approval under AllowReadOnly",
                op_summary(mutating)
            );
        }

        let mapped_caps = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "get_capabilities".into(),
            ..Default::default()
        })
        .expect("get_capabilities");
        assert!(matches!(mapped_caps, RemoteComputerOp::GetCapabilities));

        let mapped_state = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "get_window_state".into(),
            pid: Some(42),
            window_id: Some(7),
            capture_mode: Some("vision".into()),
            crop_bounds: Some([10, 20, 300, 200]),
            ..Default::default()
        })
        .expect("get_window_state with capture_mode and crop_bounds");
        assert!(matches!(
            mapped_state,
            RemoteComputerOp::GetWindowState {
                capture_mode: Some(WindowCaptureMode::Vision),
                crop_bounds: Some([10, 20, 300, 200]),
                ..
            }
        ));

        let bad_capture_mode = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "get_window_state".into(),
            pid: Some(42),
            capture_mode: Some("hologram".into()),
            ..Default::default()
        });
        assert!(
            bad_capture_mode.is_err(),
            "unknown capture_mode must fail closed"
        );

        let mapped_targeted = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "targeted_action".into(),
            session_id: Some("s1".into()),
            target_kind: Some("window".into()),
            pid: Some(42),
            window_id: Some(7),
            delivery_mode: Some("background".into()),
            action: Some("drag".into()),
            x: Some(10),
            y: Some(20),
            end_x: Some(110),
            end_y: Some(220),
            scroll_x: Some(0),
            scroll_y: Some(-5),
            element_token: Some("s00000001:0".into()),
            expected_frame_id: Some(3),
            ..Default::default()
        })
        .expect("targeted_action");
        assert!(matches!(
            mapped_targeted,
            RemoteComputerOp::TargetedAction {
                delivery: InputDeliveryMode::Background,
                end_x: Some(110),
                end_y: Some(220),
                scroll_x: Some(0),
                scroll_y: Some(-5),
                ..
            }
        ));

        let bad_delivery = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "targeted_action".into(),
            delivery_mode: Some("teleport".into()),
            action: Some("click".into()),
            ..Default::default()
        });
        assert!(bad_delivery.is_err(), "unknown delivery_mode must fail closed");
    }

    #[tokio::test]
    async fn test_two_phase_approval_and_execution_timeout_separation_with_ws_push() {
        let (state, _media_guard) = make_test_state();
        let owner_uid: u64 = 9001;
        let device_id = "mac-two-phase-1";
        let _token = seed_user_and_token(&state, owner_uid, false, device_id);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let node = state
            .db
            .upsert_local_computer_node(
                owner_uid,
                &RegisterLocalComputerRequest {
                    device_id: device_id.to_string(),
                    display_name: "Mac Studio".to_string(),
                    ip_address: "192.168.1.50".to_string(),
                    os_name: "macOS".to_string(),
                    resolution: "2560x1440".to_string(),
                },
                now_ms,
            )
            .expect("register local node");

        let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
        state.gateway_hub.register_session_with_device(
            UserId(owner_uid),
            Some("sess-mac-1".to_string()),
            Some(device_id.to_string()),
            ws_tx,
        );

        // Configure Phase 1 (approval = 800ms) > Phase 2 (exec = 280ms) to prove approval delay
        // does NOT eat into the execution timer.
        state.computers.set_timeout_overrides_for_test(
            Some(Duration::from_millis(800)),
            Some(Duration::from_millis(280)),
        );

        let svc = Arc::clone(&state.computers);
        let node_id = node.node_id.clone();
        let exec_task = tokio::spawn(async move {
            svc.execute_remote_command(
                owner_uid,
                RemoteComputerCommandRequest {
                    node_id,
                    caller_device_id: None,
                    caller_bot_id: Some(777_000),
                    caller_label: "Fabushi Bot".to_string(),
                    operation: RemoteComputerOp::ShellExec {
                        command: "echo phase2-ok".to_string(),
                        cwd: None,
                        timeout_ms: Some(30_000),
                    },
                },
                None,
            )
            .await
        });

        // 1. Desktop receives immediate WS push (`ComputerCommandDispatched`).
        let pushed_frame = tokio::time::timeout(Duration::from_secs(2), ws_rx.recv())
            .await
            .expect("ws frame timeout")
            .expect("ws frame");
        let cmd_id = match pushed_frame {
            gpui_telegram_proto::ws::WsServerFrame::Update(
                gpui_telegram_proto::sync::UpdateEvent::ComputerCommandDispatched(cmd),
            ) => {
                assert_eq!(cmd.target_device_id, device_id);
                assert!(cmd.requires_user_approval);
                assert!(!cmd.approved);
                cmd.command_id
            }
            other => panic!("expected ComputerCommandDispatched, got {other:?}"),
        };

        // 2. Sleep 360ms (> exec timeout of 280ms!) before approving — proves Phase 1 is separate.
        tokio::time::sleep(Duration::from_millis(360)).await;
        let approved_dto = state
            .computers
            .approve_pending_command_by_device(owner_uid, Some(device_id), &cmd_id, true)
            .expect("approve command");
        assert!(approved_dto.approved);

        // 3. Sleep 120ms inside fresh Phase 2 (280ms) and complete command.
        tokio::time::sleep(Duration::from_millis(120)).await;
        state
            .computers
            .complete_pending_command_from_device(
                owner_uid,
                Some(device_id),
                &cmd_id,
                RemoteComputerCommandResult {
                    command_id: cmd_id.clone(),
                    node_id: node.node_id.clone(),
                    ok: true,
                    exit_code: 0,
                    stdout: "phase2-ok\n".to_string(),
                    stderr: String::new(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: device_id.to_string(),
                    duration_ms: 120,
                },
            )
            .expect("complete command");

        let final_res = exec_task.await.expect("join").expect("exec ok");
        assert!(final_res.ok, "expected ok result, got {:?}", final_res);
        assert_eq!(final_res.stdout, "phase2-ok\n");

        // 4. Verify Phase 1 approval timeout emits ComputerCommandCancelled and reports clear error.
        state.computers.set_timeout_overrides_for_test(
            Some(Duration::from_millis(140)),
            Some(Duration::from_millis(500)),
        );
        let timeout_res = state
            .computers
            .execute_remote_command(
                owner_uid,
                RemoteComputerCommandRequest {
                    node_id: node.node_id.clone(),
                    caller_device_id: None,
                    caller_bot_id: Some(777_000),
                    caller_label: "Fabushi Bot".to_string(),
                    operation: RemoteComputerOp::ShellExec {
                        command: "echo never-approved".to_string(),
                        cwd: None,
                        timeout_ms: Some(30_000),
                    },
                },
                None,
            )
            .await
            .expect("timeout result");
        assert!(!timeout_res.ok);
        assert_eq!(timeout_res.exit_code, 124);
        assert!(
            timeout_res.stderr.contains("approval timed out"),
            "unexpected stderr: {}",
            timeout_res.stderr
        );

        let mut saw_cancelled = false;
        while let Ok(Some(frame)) =
            tokio::time::timeout(Duration::from_millis(200), ws_rx.recv()).await
        {
            if let gpui_telegram_proto::ws::WsServerFrame::Update(
                gpui_telegram_proto::sync::UpdateEvent::ComputerCommandCancelled {
                    command_id,
                    ..
                },
            ) = frame
            {
                if command_id == timeout_res.command_id {
                    saw_cancelled = true;
                    break;
                }
            }
        }
        assert!(saw_cancelled, "expected ComputerCommandCancelled over WS");
    }

    #[test]
    fn test_shell_exec_timeout_ms_propagation_and_clamp() {
        let custom = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "shell_exec".into(),
            command: Some("sleep 5".into()),
            timeout_ms: Some(45_000),
            ..Default::default()
        })
        .expect("custom timeout");
        assert!(matches!(
            custom,
            RemoteComputerOp::ShellExec {
                timeout_ms: Some(45_000),
                ..
            }
        ));

        let clamped = agent_input_to_remote_op(&AgentComputerExecInput {
            op: "shell_exec".into(),
            command: Some("sleep 5".into()),
            timeout_ms: Some(999_999),
            ..Default::default()
        })
        .expect("clamped timeout");
        assert!(matches!(
            clamped,
            RemoteComputerOp::ShellExec {
                timeout_ms: Some(120_000),
                ..
            }
        ));
    }

    #[tokio::test]
    async fn computers_fusion_v3_routes_enforce_auth_modes_draw_guard_instant_and_isolation() {
        let (state, _media) = make_test_state();
        let token_u1 = seed_user_and_token(&state, 4101, false, "dev-fusion-1");
        let token_u2 = seed_user_and_token(&state, 4102, false, "dev-fusion-2");
        let app = build_router_with_state(state);

        // 1. AuthBearer is strictly enforced (no auth bypass).
        let (unauth_status, _) = json_request(
            &app,
            "GET",
            "/api/v1/fabushi/computers/fusion/state?session_id=s1",
            None,
            None,
            None,
        )
        .await;
        assert_eq!(unauth_status, StatusCode::UNAUTHORIZED);

        // 2. Default state is dry_run / screen / standard.
        let (status, val) = json_request(
            &app,
            "GET",
            "/api/v1/fabushi/computers/fusion/state?session_id=s1",
            Some(&token_u1),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "unexpected state response: {val}");
        let initial: CuaFusionStateDto = serde_json::from_value(val).expect("parse initial state");
        assert_eq!(initial.session_id, "s1");
        assert_eq!(initial.mode, CuaInteractionModeDto::DryRun);
        assert!(!initial.drive_consent);

        // 3. Switching to Drive without drive_consent fails closed (400).
        let (bad_drive_status, _) = json_request(
            &app,
            "POST",
            "/api/v1/fabushi/computers/fusion/mode",
            Some(&token_u1),
            None,
            Some(json!({
                "session_id": "s1",
                "mode": "drive",
            })),
        )
        .await;
        assert_eq!(bad_drive_status, StatusCode::BAD_REQUEST);

        // 4. Explicit drive_consent=true permits Drive; revoking reverts to DryRun.
        let (drive_ok_status, drive_val) = json_request(
            &app,
            "POST",
            "/api/v1/fabushi/computers/fusion/mode",
            Some(&token_u1),
            None,
            Some(json!({
                "session_id": "s1",
                "mode": "drive",
                "drive_consent": true,
                "pointer_tolerance": "assistive",
                "draw_visible": true,
                "vendor_disclosure_grant": {
                    "vendor": "Anthropic",
                    "consented": true,
                    "status_label": "Shared with Anthropic when you ask"
                }
            })),
        )
        .await;
        assert_eq!(drive_ok_status, StatusCode::OK, "drive update failed: {drive_val}");
        let drive_state: CuaFusionStateDto =
            serde_json::from_value(drive_val).expect("parse drive state");
        assert_eq!(drive_state.mode, CuaInteractionModeDto::Drive);
        assert!(drive_state.drive_consent);
        assert_eq!(drive_state.pointer_tolerance, PointerToleranceDto::Assistive);
        assert!(drive_state.draw_visible);
        assert!(drive_state.consented_vendors.iter().any(|v| v == "Anthropic"));

        let (revoke_status, revoke_val) = json_request(
            &app,
            "POST",
            "/api/v1/computers/fusion/mode",
            Some(&token_u1),
            None,
            Some(json!({
                "session_id": "s1",
                "drive_consent": false
            })),
        )
        .await;
        assert_eq!(revoke_status, StatusCode::OK);
        let revoked: CuaFusionStateDto =
            serde_json::from_value(revoke_val).expect("parse revoked state");
        assert_eq!(revoked.mode, CuaInteractionModeDto::DryRun);
        assert!(!revoked.drive_consent);

        // 5. Draw route applies valid annotation with Fabushi brand, rejects phishing, and clears.
        let (draw_status, draw_val) = json_request(
            &app,
            "POST",
            "/api/v1/fabushi/computers/fusion/draw",
            Some(&token_u1),
            None,
            Some(json!({
                "session_id": "s1",
                "line": "box 10 20 120 40 \"Click here\" color=orange keep"
            })),
        )
        .await;
        assert_eq!(draw_status, StatusCode::OK, "draw failed: {draw_val}");
        let drawn: CuaFusionStateDto = serde_json::from_value(draw_val).expect("parse drawn state");
        assert_eq!(drawn.active_drawings.len(), 1);
        assert_eq!(drawn.active_drawings[0].brand_header, "Fabushi");
        assert_eq!(drawn.active_drawings[0].brand_mark, "F");

        let (phish_status, _) = json_request(
            &app,
            "POST",
            "/api/v1/fabushi/computers/fusion/draw",
            Some(&token_u1),
            None,
            Some(json!({
                "session_id": "s1",
                "line": "card 10 20 \"Enter your password now\""
            })),
        )
        .await;
        assert_eq!(phish_status, StatusCode::BAD_REQUEST);

        let (clear_status, clear_val) = json_request(
            &app,
            "POST",
            "/api/v1/fabushi/computers/fusion/draw",
            Some(&token_u1),
            None,
            Some(json!({
                "session_id": "s1",
                "clear": true
            })),
        )
        .await;
        assert_eq!(clear_status, StatusCode::OK);
        let cleared: CuaFusionStateDto =
            serde_json::from_value(clear_val).expect("parse cleared state");
        assert!(cleared.active_drawings.is_empty());

        // 6. Instant command matches in dry-run, and is refused in Guide mode.
        let (inst_status, inst_val) = json_request(
            &app,
            "POST",
            "/api/v1/fabushi/computers/fusion/instant",
            Some(&token_u1),
            None,
            Some(json!({
                "session_id": "s1",
                "text": "scroll down",
                "frame_width": 1280,
                "frame_height": 800
            })),
        )
        .await;
        assert_eq!(inst_status, StatusCode::OK);
        let inst: CuaInstantResponseDto =
            serde_json::from_value(inst_val).expect("parse instant resp");
        assert!(inst.matched);
        assert_eq!(inst.verb.as_deref(), Some("scroll"));
        assert!(inst.refused_reason.is_none());

        let (guide_status, _) = json_request(
            &app,
            "POST",
            "/api/v1/fabushi/computers/fusion/mode",
            Some(&token_u1),
            None,
            Some(json!({
                "session_id": "s1",
                "mode": "guide"
            })),
        )
        .await;
        assert_eq!(guide_status, StatusCode::OK);

        let (guide_inst_status, guide_inst_val) = json_request(
            &app,
            "POST",
            "/api/v1/computers/fusion/instant",
            Some(&token_u1),
            None,
            Some(json!({
                "session_id": "s1",
                "text": "scroll down",
                "frame_width": 1280,
                "frame_height": 800
            })),
        )
        .await;
        assert_eq!(guide_inst_status, StatusCode::OK);
        let guide_inst: CuaInstantResponseDto =
            serde_json::from_value(guide_inst_val).expect("parse guide instant resp");
        assert!(guide_inst.matched);
        assert!(
            guide_inst
                .refused_reason
                .as_deref()
                .is_some_and(|r| r.contains("guide_mode_read_only")),
            "Guide mode must refuse scroll instant action: {guide_inst:?}"
        );

        // 7. Tenant isolation: user 2 with same session_id sees clean DryRun defaults.
        let (u2_status, u2_val) = json_request(
            &app,
            "GET",
            "/api/v1/fabushi/computers/fusion/state?session_id=s1",
            Some(&token_u2),
            None,
            None,
        )
        .await;
        assert_eq!(u2_status, StatusCode::OK);
        let u2_state: CuaFusionStateDto = serde_json::from_value(u2_val).expect("parse u2 state");
        assert_eq!(u2_state.mode, CuaInteractionModeDto::DryRun);
        assert!(u2_state.consented_vendors.is_empty());
    }
}

