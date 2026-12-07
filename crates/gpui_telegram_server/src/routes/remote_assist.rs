use crate::db::mcp_oauth_store::{random_hex, sha256_hex};
use crate::db::remote_assist_store::{
    ASSIST_RELAY_TOKEN_DEFAULT_TTL_MS, AssistVerifyOutcome, RemoteAssistDeviceRecord,
    RemoteSessionRecord, is_valid_custom_assist_code, normalize_assist_id,
};
use crate::routes::err_resp;
use crate::server::{AppState, AuthBearer, ClientIp};
use axum::{
    body::Bytes,
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use chrono::Utc;
use gpui_telegram_core::types::{ChatId, UserId};
use gpui_telegram_proto::computer_contracts::ComputerNodeKind;
use gpui_telegram_proto::remote_control_contracts::{
    AssistAllowRequest, AssistCodeMode, AssistSetCodeRequest, AssistStartRequest,
    AssistStartResponse, RemoteAssistConfigDto, RemoteAssistPermissionsDto,
    RemoteAssistRespondRequest, RemoteControlMode, RemoteControllerKind,
    RemoteSessionDisconnectRequest, RemoteSessionDto, RemoteSessionTelemetryDto,
    RemoteSessionsResponse,
};
use gpui_telegram_proto::sync::events::UpdateEvent;
use gpui_telegram_proto::tailnet_contracts::TailnetRelayMode;
use gpui_telegram_proto::ws::WsServerFrame;
use gpui_telegram_webrtc::signaling::SignalingFrame;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::watch;

const ASSIST_IP_WINDOW_MS: i64 = 60_000;
const ASSIST_IP_MAX_ATTEMPTS: usize = 15;
const ASSIST_ID_WINDOW_MS: i64 = 5 * 60_000;
const ASSIST_ID_MAX_ATTEMPTS: usize = 5;
const ASSIST_RATE_LIMIT_MAX_KEYS: usize = 10_000;

#[derive(Debug, Default)]
struct SlidingWindowLimiter {
    buckets: HashMap<String, Vec<i64>>,
}

impl SlidingWindowLimiter {
    fn prune_capacity(&mut self, key: &str, cutoff: i64) {
        if self.buckets.len() >= ASSIST_RATE_LIMIT_MAX_KEYS && !self.buckets.contains_key(key) {
            self.buckets.retain(|_, ts| {
                ts.retain(|&t| t > cutoff);
                !ts.is_empty()
            });
            if self.buckets.len() >= ASSIST_RATE_LIMIT_MAX_KEYS {
                if let Some(first_k) = self.buckets.keys().next().cloned() {
                    self.buckets.remove(&first_k);
                }
            }
        }
    }

    fn check_only(&mut self, key: &str, now_ms: i64, window_ms: i64, limit: usize) -> Result<(), i64> {
        let cutoff = now_ms.saturating_sub(window_ms);
        if let Some(entry) = self.buckets.get_mut(key) {
            entry.retain(|&t| t > cutoff);
            if entry.len() >= limit {
                let unlock_ms = entry
                    .first()
                    .copied()
                    .unwrap_or(now_ms)
                    .saturating_add(window_ms);
                return Err(unlock_ms);
            }
            if entry.is_empty() {
                self.buckets.remove(key);
            }
        }
        Ok(())
    }

    fn check_and_record(&mut self, key: &str, now_ms: i64, window_ms: i64, limit: usize) -> Result<(), i64> {
        let cutoff = now_ms.saturating_sub(window_ms);
        self.prune_capacity(key, cutoff);
        let entry = self.buckets.entry(key.to_string()).or_default();
        entry.retain(|&t| t > cutoff);
        if entry.len() >= limit {
            let unlock_ms = entry
                .first()
                .copied()
                .unwrap_or(now_ms)
                .saturating_add(window_ms);
            return Err(unlock_ms);
        }
        entry.push(now_ms);
        Ok(())
    }

    /// Records a failed attempt and returns `Some(locked_until_ms)` as soon as `limit` failures
    /// are reached (matching DB `ASSIST_MAX_FAILED_ATTEMPTS = 5` so attempt #5 returns 429 for
    /// both valid and nonexistent `assist_id`s).
    fn record_failure(&mut self, key: &str, now_ms: i64, window_ms: i64, limit: usize) -> Option<i64> {
        let cutoff = now_ms.saturating_sub(window_ms);
        self.prune_capacity(key, cutoff);
        let entry = self.buckets.entry(key.to_string()).or_default();
        entry.retain(|&t| t > cutoff);
        entry.push(now_ms);
        if entry.len() >= limit {
            Some(now_ms.saturating_add(window_ms))
        } else {
            None
        }
    }

    fn reset(&mut self, key: &str) {
        self.buckets.remove(key);
    }
}

#[derive(Debug, Clone)]
pub struct ActiveRemoteSessionEntry {
    pub owner_user_id: u64,
    pub controller_user_id: Option<u64>,
    pub dto: RemoteSessionDto,
    pub family_id: Option<String>,
    pub cancel_tx: watch::Sender<bool>,
}

#[derive(Debug, Clone)]
pub struct RemoteSessionCreate {
    pub session_id: String,
    pub owner_user_id: u64,
    pub controller_user_id: Option<u64>,
    pub controller_kind: RemoteControllerKind,
    pub controller_name: String,
    pub controller_platform: String,
    pub controller_id: String,
    pub target_node_id: String,
    pub target_device_id: String,
    pub mode: RemoteControlMode,
    pub active_tool: Option<String>,
    pub relay_mode: TailnetRelayMode,
    pub family_id: Option<String>,
    pub temp_relay_token_hash: Option<String>,
    pub token_expires_at_ms: Option<i64>,
    pub consent_status: Option<String>,
    pub permissions: Option<RemoteAssistPermissionsDto>,
}

#[derive(Debug, Default)]
pub struct RemoteSessionRegistry {
    sessions: RwLock<HashMap<String, ActiveRemoteSessionEntry>>,
    assist_ip_limiter: Mutex<SlidingWindowLimiter>,
    assist_id_limiter: Mutex<SlidingWindowLimiter>,
}

impl RemoteSessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check_assist_rate_limit(
        &self,
        client_ip: &str,
        normalized_assist_id: &str,
        now_ms: i64,
    ) -> Result<(), i64> {
        let ip_key = if client_ip.trim().is_empty() {
            "unknown"
        } else {
            client_ip.trim()
        };
        self.assist_ip_limiter.lock().check_and_record(
            ip_key,
            now_ms,
            ASSIST_IP_WINDOW_MS,
            ASSIST_IP_MAX_ATTEMPTS,
        )?;
        if !normalized_assist_id.is_empty() {
            self.assist_id_limiter.lock().check_only(
                normalized_assist_id,
                now_ms,
                ASSIST_ID_WINDOW_MS,
                ASSIST_ID_MAX_ATTEMPTS,
            )?;
        }
        Ok(())
    }

    pub fn record_assist_id_failure(&self, normalized_assist_id: &str, now_ms: i64) -> Option<i64> {
        if normalized_assist_id.is_empty() {
            return None;
        }
        self.assist_id_limiter.lock().record_failure(
            normalized_assist_id,
            now_ms,
            ASSIST_ID_WINDOW_MS,
            ASSIST_ID_MAX_ATTEMPTS,
        )
    }

    pub fn reset_assist_id_failures(&self, normalized_assist_id: &str) {
        if !normalized_assist_id.is_empty() {
            self.assist_id_limiter.lock().reset(normalized_assist_id);
        }
    }

    pub fn subscribe_cancel(&self, session_id: &str) -> Option<watch::Receiver<bool>> {
        self.sessions
            .read()
            .get(session_id)
            .map(|e| e.cancel_tx.subscribe())
    }

    pub fn register_or_touch(
        &self,
        state: &AppState,
        req: RemoteSessionCreate,
    ) -> (RemoteSessionDto, watch::Receiver<bool>) {
        let now_ms = Utc::now().timestamp_millis();

        {
            let mut guard = self.sessions.write();
            if let Some(existing) = guard.get_mut(&req.session_id) {
                existing.dto.last_activity_ms = now_ms;
                if let Some(ref tool) = req.active_tool {
                    existing.dto.active_tool = Some(tool.clone());
                }
                if !req.target_node_id.is_empty() {
                    existing.dto.target_node_id = req.target_node_id.clone();
                }
                let rx = existing.cancel_tx.subscribe();
                let dto_clone = existing.dto.clone();
                let owner_uid = existing.owner_user_id;
                drop(guard);
                let _ = state.db.update_remote_session_activity(
                    &req.session_id,
                    dto_clone.active_tool.as_deref(),
                    now_ms,
                );
                broadcast_control_activity(state, owner_uid, &dto_clone, true);
                return (dto_clone, rx);
            }
        }

        let consent_status = req
            .consent_status
            .clone()
            .unwrap_or_else(|| "approved".to_string());
        let permissions_json = req
            .permissions
            .as_ref()
            .and_then(|p| serde_json::to_string(p).ok())
            .unwrap_or_else(|| "{}".to_string());

        let dto = RemoteSessionDto {
            session_id: req.session_id.clone(),
            controller_kind: req.controller_kind,
            controller_name: req.controller_name.clone(),
            controller_platform: req.controller_platform.clone(),
            controller_id: req.controller_id.clone(),
            target_node_id: req.target_node_id.clone(),
            target_device_id: req.target_device_id.clone(),
            mode: req.mode,
            active_tool: req.active_tool.clone(),
            relay_mode: req.relay_mode,
            rtt_ms: None,
            fps: None,
            bitrate_kbps: None,
            packet_loss_pct: None,
            codec: None,
            consent_status: Some(consent_status.clone()),
            permissions: req.permissions.clone(),
            started_at_ms: now_ms,
            last_activity_ms: now_ms,
        };

        let db_rec = RemoteSessionRecord {
            session_id: req.session_id.clone(),
            owner_user_id: req.owner_user_id,
            controller_user_id: req.controller_user_id,
            controller_kind: controller_kind_to_str(&req.controller_kind).to_string(),
            controller_name: req.controller_name,
            controller_platform: req.controller_platform,
            controller_id: req.controller_id,
            target_node_id: req.target_node_id,
            target_device_id: req.target_device_id,
            mode: control_mode_to_str(&req.mode).to_string(),
            active_tool: req.active_tool,
            relay_mode: req.relay_mode.as_str().to_string(),
            rtt_ms: None,
            fps: None,
            bitrate_kbps: None,
            packet_loss_pct: None,
            codec: None,
            consent_status,
            permissions_json,
            temp_relay_token_hash: req.temp_relay_token_hash,
            token_expires_at_ms: req.token_expires_at_ms,
            family_id: req.family_id.clone(),
            started_at_ms: now_ms,
            last_activity_ms: now_ms,
            ended_at_ms: None,
            end_reason: None,
        };
        let _ = state.db.insert_remote_session(&db_rec);

        let (cancel_tx, cancel_rx) = watch::channel(false);
        {
            let mut guard = self.sessions.write();
            guard.insert(
                req.session_id,
                ActiveRemoteSessionEntry {
                    owner_user_id: req.owner_user_id,
                    controller_user_id: req.controller_user_id,
                    dto: dto.clone(),
                    family_id: req.family_id,
                    cancel_tx,
                },
            );
        }
        broadcast_control_activity(state, req.owner_user_id, &dto, true);
        (dto, cancel_rx)
    }

    pub fn respond_assist_consent(
        &self,
        state: &AppState,
        owner_user_id: u64,
        session_id: &str,
        accept: bool,
        permissions: RemoteAssistPermissionsDto,
    ) -> Result<Option<RemoteSessionDto>, gpui_telegram_core::error::TelegramError> {
        let now_ms = Utc::now().timestamp_millis();
        let perms_json = serde_json::to_string(&permissions).unwrap_or_else(|_| "{}".to_string());
        let updated_rec = state.db.respond_remote_assist_consent(
            owner_user_id,
            session_id,
            accept,
            &perms_json,
            now_ms,
        )?;
        let Some(rec) = updated_rec else {
            return Ok(None);
        };
        let dto = db_session_to_dto(&rec);
        if accept {
            let mut guard = self.sessions.write();
            if let Some(entry) = guard.get_mut(session_id) {
                entry.dto.consent_status = Some("approved".to_string());
                entry.dto.permissions = Some(permissions);
                entry.dto.last_activity_ms = now_ms;
            }
            drop(guard);
            broadcast_control_activity(state, owner_user_id, &dto, true);
            if let Some(ctrl_uid) = rec.controller_user_id {
                broadcast_assist_consent_event(state, ctrl_uid, &dto, true);
            }
        } else {
            let removed = self.sessions.write().remove(session_id);
            if let Some(entry) = removed {
                let _ = entry.cancel_tx.send(true);
            }
            state.tailnet.unregister_assist_guests_by_session(session_id);
            broadcast_control_activity(state, owner_user_id, &dto, false);
            if let Some(ctrl_uid) = rec.controller_user_id {
                broadcast_assist_consent_event(state, ctrl_uid, &dto, false);
            }
        }
        Ok(Some(dto))
    }

    pub fn update_telemetry(
        &self,
        state: &AppState,
        session_id: &str,
        tel: &RemoteSessionTelemetryDto,
    ) -> bool {
        let now_ms = Utc::now().timestamp_millis();
        let relay = TailnetRelayMode::parse(&tel.relay_mode);
        let codec_opt = (!tel.codec.trim().is_empty()).then(|| tel.codec.trim().to_string());
        {
            let mut guard = self.sessions.write();
            if let Some(entry) = guard.get_mut(session_id) {
                entry.dto.rtt_ms = Some(tel.rtt_ms);
                entry.dto.fps = Some(tel.fps);
                entry.dto.bitrate_kbps = Some(tel.bitrate_kbps);
                entry.dto.packet_loss_pct = Some(tel.packet_loss_pct);
                entry.dto.codec = codec_opt.clone();
                entry.dto.relay_mode = relay;
                entry.dto.last_activity_ms = now_ms;
            }
        }
        state
            .db
            .update_remote_session_telemetry(
                session_id,
                Some(relay.as_str()),
                Some(tel.rtt_ms),
                Some(tel.fps),
                Some(tel.bitrate_kbps),
                Some(tel.packet_loss_pct),
                codec_opt.as_deref(),
                now_ms,
            )
            .unwrap_or(false)
    }

    pub fn update_active_tool(
        &self,
        state: &AppState,
        session_id: &str,
        active_tool: Option<&str>,
    ) {
        let now_ms = Utc::now().timestamp_millis();
        let dto_opt = {
            let mut guard = self.sessions.write();
            if let Some(entry) = guard.get_mut(session_id) {
                entry.dto.active_tool = active_tool.map(ToString::to_string);
                entry.dto.last_activity_ms = now_ms;
                Some((entry.owner_user_id, entry.dto.clone()))
            } else {
                None
            }
        };
        if let Some((owner_uid, dto)) = dto_opt {
            let _ = state
                .db
                .update_remote_session_activity(session_id, active_tool, now_ms);
            broadcast_control_activity(state, owner_uid, &dto, true);
        }
    }

    pub fn list_active(&self, state: &AppState, owner_user_id: u64) -> Vec<RemoteSessionDto> {
        let mem: Vec<RemoteSessionDto> = self
            .sessions
            .read()
            .values()
            .filter(|e| e.owner_user_id == owner_user_id && !*e.cancel_tx.borrow())
            .map(|e| e.dto.clone())
            .collect();

        let db_list = state
            .db
            .list_active_remote_sessions(owner_user_id)
            .unwrap_or_default();

        let mut by_id: HashMap<String, RemoteSessionDto> = HashMap::new();
        for rec in db_list {
            by_id.insert(rec.session_id.clone(), db_session_to_dto(&rec));
        }
        for dto in mem {
            by_id.insert(dto.session_id.clone(), dto);
        }
        let mut out: Vec<RemoteSessionDto> = by_id.into_values().collect();
        out.sort_by(|a, b| b.started_at_ms.cmp(&a.started_at_ms));
        out
    }

    pub fn disconnect_session(
        &self,
        state: &AppState,
        owner_user_id: u64,
        session_id: &str,
        reason: &str,
    ) -> bool {
        let now_ms = Utc::now().timestamp_millis();
        let removed = {
            let mut guard = self.sessions.write();
            if guard
                .get(session_id)
                .is_some_and(|e| e.owner_user_id == owner_user_id)
            {
                guard.remove(session_id)
            } else {
                None
            }
        };
        let db_ended = state
            .db
            .end_remote_session(owner_user_id, session_id, reason, now_ms)
            .unwrap_or(false);

        state.mcp_sessions.terminate_session(session_id);
        state.tailnet.unregister_assist_guests_by_session(session_id);

        if let Some(entry) = removed {
            let _ = entry.cancel_tx.send(true);
            broadcast_control_activity(state, entry.owner_user_id, &entry.dto, false);
            true
        } else {
            db_ended
        }
    }

    pub fn disconnect_all(&self, state: &AppState, owner_user_id: u64, reason: &str) -> usize {
        let now_ms = Utc::now().timestamp_millis();
        let removed: Vec<ActiveRemoteSessionEntry> = {
            let mut guard = self.sessions.write();
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, e)| e.owner_user_id == owner_user_id)
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter().filter_map(|id| guard.remove(&id)).collect()
        };

        let db_ids = state
            .db
            .end_all_remote_sessions(owner_user_id, reason, now_ms)
            .unwrap_or_default();

        state.mcp_sessions.terminate_all_for_user(owner_user_id);
        let _ = state
            .computers
            .abort_user_pending_commands(owner_user_id, reason);

        for sid in &db_ids {
            state.tailnet.unregister_assist_guests_by_session(sid);
        }
        let count = removed.len().max(db_ids.len());
        for entry in removed {
            let _ = entry.cancel_tx.send(true);
            state.mcp_sessions.terminate_session(&entry.dto.session_id);
            state
                .tailnet
                .unregister_assist_guests_by_session(&entry.dto.session_id);
            broadcast_control_activity(state, entry.owner_user_id, &entry.dto, false);
        }
        count
    }

    pub fn disconnect_by_family_id(
        &self,
        state: &AppState,
        owner_user_id: u64,
        family_id: &str,
        reason: &str,
    ) -> usize {
        let now_ms = Utc::now().timestamp_millis();
        let removed: Vec<ActiveRemoteSessionEntry> = {
            let mut guard = self.sessions.write();
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, e)| {
                    e.owner_user_id == owner_user_id && e.family_id.as_deref() == Some(family_id)
                })
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter().filter_map(|id| guard.remove(&id)).collect()
        };

        state.mcp_sessions.terminate_by_family_id(family_id);
        let db_ids = state
            .db
            .end_remote_sessions_by_family_id(owner_user_id, family_id, reason, now_ms)
            .unwrap_or_default();

        let mut count = db_ids.len();
        for entry in removed {
            count = count.max(1);
            let _ = entry.cancel_tx.send(true);
            let _ =
                state
                    .db
                    .end_remote_session(owner_user_id, &entry.dto.session_id, reason, now_ms);
            state
                .tailnet
                .unregister_assist_guests_by_session(&entry.dto.session_id);
            broadcast_control_activity(state, entry.owner_user_id, &entry.dto, false);
        }
        count
    }

    /// Reaps idle remote sessions across memory and SQLite so crashed/disconnected sessions do
    /// not stay permanently marked active.
    pub fn reap_idle_sessions(&self, state: &AppState, idle_ttl_ms: i64, now_ms: i64) -> usize {
        let cutoff = now_ms.saturating_sub(idle_ttl_ms);
        let stale_mem: Vec<ActiveRemoteSessionEntry> = {
            let mut guard = self.sessions.write();
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, e)| e.dto.last_activity_ms < cutoff)
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter().filter_map(|id| guard.remove(&id)).collect()
        };
        let db_reaped = state
            .db
            .reap_idle_remote_sessions(cutoff, now_ms)
            .unwrap_or_default();

        for (_, sid) in &db_reaped {
            state.tailnet.unregister_assist_guests_by_session(sid);
        }
        for entry in &stale_mem {
            let _ = entry.cancel_tx.send(true);
            state
                .tailnet
                .unregister_assist_guests_by_session(&entry.dto.session_id);
            broadcast_control_activity(state, entry.owner_user_id, &entry.dto, false);
        }
        stale_mem.len().max(db_reaped.len())
    }
}

fn broadcast_control_activity(
    state: &AppState,
    owner_user_id: u64,
    dto: &RemoteSessionDto,
    active: bool,
) {
    let is_pending_consent = dto.consent_status.as_deref() == Some("pending_host_consent");
    let label = match dto.controller_kind {
        RemoteControllerKind::AiMcp => "本机被控中 (AI MCP)",
        RemoteControllerKind::AssistGuest if is_pending_consent => "远程协助请求待确认",
        RemoteControllerKind::AssistGuest => "本机被控中 (远程协助)",
        _ => "本机被控中",
    };
    let status_state = if !active {
        "remote_control_ended".to_string()
    } else if is_pending_consent {
        format!("assist_consent_requested:{}", dto.session_id)
    } else {
        format!("{label}: {}", dto.controller_name)
    };
    let detail_json = json!({
        "session_id": dto.session_id,
        "controller_kind": controller_kind_to_str(&dto.controller_kind),
        "controller_name": dto.controller_name,
        "controller_platform": dto.controller_platform,
        "target_node_id": dto.target_node_id,
        "target_device_id": dto.target_device_id,
        "active": active,
        "active_tool": dto.active_tool,
        "consent_status": dto.consent_status,
        "permissions": dto.permissions,
        "banner": label,
    });
    let event = UpdateEvent::BotActivityChanged {
        chat_id: ChatId(0),
        bot_user_id: UserId(owner_user_id),
        state: status_state,
        detail: Some(detail_json.to_string()),
    };
    state
        .gateway_hub
        .broadcast_to_user(UserId(owner_user_id), WsServerFrame::Update(event));
}

fn broadcast_assist_consent_event(
    state: &AppState,
    controller_user_id: u64,
    dto: &RemoteSessionDto,
    approved: bool,
) {
    let status_state = if approved {
        format!("assist_consent_approved:{}", dto.session_id)
    } else {
        format!("assist_consent_denied:{}", dto.session_id)
    };
    let detail_json = json!({
        "session_id": dto.session_id,
        "approved": approved,
        "consent_status": dto.consent_status,
        "permissions": dto.permissions,
        "target_node_id": dto.target_node_id,
        "target_device_id": dto.target_device_id,
    });
    let event = UpdateEvent::BotActivityChanged {
        chat_id: ChatId(0),
        bot_user_id: UserId(controller_user_id),
        state: status_state,
        detail: Some(detail_json.to_string()),
    };
    state
        .gateway_hub
        .broadcast_to_user(UserId(controller_user_id), WsServerFrame::Update(event));
}

fn controller_kind_to_str(kind: &RemoteControllerKind) -> &'static str {
    match kind {
        RemoteControllerKind::OwnDevice => "own_device",
        RemoteControllerKind::AssistGuest => "assist_guest",
        RemoteControllerKind::AiMcp => "ai_mcp",
        RemoteControllerKind::Cli => "cli",
    }
}

fn parse_controller_kind(raw: &str) -> RemoteControllerKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "assist_guest" => RemoteControllerKind::AssistGuest,
        "own_device" => RemoteControllerKind::OwnDevice,
        "cli" => RemoteControllerKind::Cli,
        _ => RemoteControllerKind::AiMcp,
    }
}

fn control_mode_to_str(mode: &RemoteControlMode) -> &'static str {
    match mode {
        RemoteControlMode::Desktop => "desktop",
        RemoteControlMode::Terminal => "terminal",
        RemoteControlMode::FileTransfer => "file_transfer",
        RemoteControlMode::AiControl => "ai_control",
    }
}

fn parse_control_mode(raw: &str) -> RemoteControlMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "terminal" => RemoteControlMode::Terminal,
        "file_transfer" => RemoteControlMode::FileTransfer,
        "ai_control" => RemoteControlMode::AiControl,
        _ => RemoteControlMode::Desktop,
    }
}

fn db_session_to_dto(rec: &RemoteSessionRecord) -> RemoteSessionDto {
    let permissions = serde_json::from_str::<RemoteAssistPermissionsDto>(&rec.permissions_json)
        .ok()
        .filter(|_| rec.permissions_json.trim() != "{}");
    RemoteSessionDto {
        session_id: rec.session_id.clone(),
        controller_kind: parse_controller_kind(&rec.controller_kind),
        controller_name: rec.controller_name.clone(),
        controller_platform: rec.controller_platform.clone(),
        controller_id: rec.controller_id.clone(),
        target_node_id: rec.target_node_id.clone(),
        target_device_id: rec.target_device_id.clone(),
        mode: parse_control_mode(&rec.mode),
        active_tool: rec.active_tool.clone(),
        relay_mode: TailnetRelayMode::parse(&rec.relay_mode),
        rtt_ms: rec.rtt_ms,
        fps: rec.fps,
        bitrate_kbps: rec.bitrate_kbps,
        packet_loss_pct: rec.packet_loss_pct,
        codec: rec.codec.clone(),
        consent_status: Some(rec.consent_status.clone()),
        permissions,
        started_at_ms: rec.started_at_ms,
        last_activity_ms: rec.last_activity_ms,
    }
}

fn assist_record_to_dto(rec: &RemoteAssistDeviceRecord, mask_temp: bool) -> RemoteAssistConfigDto {
    let mode = if rec.code_mode == "custom" {
        AssistCodeMode::Custom
    } else {
        AssistCodeMode::Temporary
    };
    let current_code = if mask_temp {
        None
    } else {
        rec.temp_code.clone()
    };
    RemoteAssistConfigDto {
        assist_id: rec.assist_id.clone(),
        allow_assist: rec.allow_assist,
        code_mode: mode,
        current_code,
        expires_at_ms: rec.expires_at_ms,
    }
}

fn extract_device_id(
    headers: &HeaderMap,
    query_dev: Option<&str>,
    body_dev: Option<&str>,
) -> String {
    if let Some(d) = body_dev.map(str::trim).filter(|s| !s.is_empty()) {
        return d.to_string();
    }
    if let Some(d) = query_dev.map(str::trim).filter(|s| !s.is_empty()) {
        return d.to_string();
    }
    if let Some(d) = headers
        .get("x-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return d.to_string();
    }
    "default".to_string()
}

pub(crate) fn verify_user_bearer_token(token: &str, state: &AppState) -> Option<UserId> {
    if token.is_empty() {
        return None;
    }
    match state.session_store.verify_token_with_status(token) {
        Ok(crate::auth::session_store::TokenVerifyOutcome::Valid(rec)) => {
            return Some(UserId(rec.user_id));
        }
        Ok(crate::auth::session_store::TokenVerifyOutcome::Rejected) => return None,
        Ok(crate::auth::session_store::TokenVerifyOutcome::NotFound) | Err(_) => {}
    }
    if let Some(sess) = state.session_manager.verify_token(token) {
        return Some(sess.user_id);
    }
    None
}

fn resolve_optional_user(headers: &HeaderMap, state: &AppState) -> Option<u64> {
    let auth_header = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())?;
    let token = auth_header.strip_prefix("Bearer ").map(str::trim)?;
    if token.is_empty() {
        return None;
    }
    if let Some(uid) = verify_user_bearer_token(token, state) {
        return Some(uid.0);
    }
    if let Ok(Some(tok)) = state
        .db
        .verify_mcp_access_token(token, Utc::now().timestamp_millis())
    {
        return Some(tok.user_id);
    }
    None
}

#[derive(Debug, Default, Deserialize)]
pub struct AssistInfoQuery {
    pub device_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct OptionalDeviceBody {
    pub device_id: Option<String>,
}

/// `GET /api/v1/remote/assist/info` (and `/api/v1/fabushi/remote/assist/info`)
pub async fn assist_info(
    auth: AuthBearer,
    headers: HeaderMap,
    Query(q): Query<AssistInfoQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let device_id = extract_device_id(&headers, q.device_id.as_deref(), None);
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .get_or_init_assist_device(auth.user_id.0, &device_id, now_ms)
    {
        Ok(rec) => (StatusCode::OK, Json(assist_record_to_dto(&rec, false))).into_response(),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
            &e.to_string(),
        ),
    }
}

/// `POST /api/v1/remote/assist/reset-code` (and `/api/v1/fabushi/remote/assist/reset-code`)
pub async fn assist_reset_code(
    auth: AuthBearer,
    headers: HeaderMap,
    Query(q): Query<AssistInfoQuery>,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let parsed_dev = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<OptionalDeviceBody>(&body)
            .ok()
            .and_then(|b| b.device_id)
    };
    let device_id = extract_device_id(&headers, q.device_id.as_deref(), parsed_dev.as_deref());
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .reset_assist_temp_code(auth.user_id.0, &device_id, now_ms)
    {
        Ok(rec) => (StatusCode::OK, Json(assist_record_to_dto(&rec, false))).into_response(),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
            &e.to_string(),
        ),
    }
}

/// `POST /api/v1/remote/assist/set-code` (and `/api/v1/fabushi/remote/assist/set-code`)
pub async fn assist_set_code(
    auth: AuthBearer,
    headers: HeaderMap,
    Query(q): Query<AssistInfoQuery>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<AssistSetCodeRequest>,
) -> Response {
    if !is_valid_custom_assist_code(&req.code) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_assist_code",
            "Custom assist code must be 8-16 ASCII alphanumeric characters containing both letters and digits",
        );
    }
    let device_id = extract_device_id(&headers, q.device_id.as_deref(), None);
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .set_assist_custom_code(auth.user_id.0, &device_id, &req.code, now_ms)
    {
        Ok(rec) => (StatusCode::OK, Json(assist_record_to_dto(&rec, true))).into_response(),
        Err(e) => err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_assist_code",
            &e.to_string(),
        ),
    }
}

/// `POST /api/v1/remote/assist/allow` (and `/api/v1/fabushi/remote/assist/allow`)
pub async fn assist_allow(
    auth: AuthBearer,
    headers: HeaderMap,
    Query(q): Query<AssistInfoQuery>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<AssistAllowRequest>,
) -> Response {
    let device_id = extract_device_id(&headers, q.device_id.as_deref(), None);
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .set_assist_allow(auth.user_id.0, &device_id, req.allow_assist, now_ms)
    {
        Ok(rec) => {
            if !req.allow_assist {
                let sessions = state.remote_sessions.list_active(&state, auth.user_id.0);
                for s in sessions {
                    if s.controller_kind == RemoteControllerKind::AssistGuest
                        && (s.target_device_id == device_id || device_id == "default")
                    {
                        state.remote_sessions.disconnect_session(
                            &state,
                            auth.user_id.0,
                            &s.session_id,
                            "assist_disabled_by_host",
                        );
                    }
                }
            }
            (StatusCode::OK, Json(assist_record_to_dto(&rec, false))).into_response()
        }
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
            &e.to_string(),
        ),
    }
}

fn unified_invalid_assist_credentials_resp() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": "invalid_assist_credentials",
            "message": "Invalid remote assist ID or connection code"
        })),
    )
        .into_response()
}

/// `POST /api/v1/remote/assist/start` (and `/api/v1/fabushi/remote/assist/start`)
pub async fn assist_start(
    headers: HeaderMap,
    client_ip: Option<Extension<ClientIp>>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<AssistStartRequest>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    let ip_str = client_ip
        .as_ref()
        .map(|c| c.0.0.as_str())
        .unwrap_or("local");
    let normalized_id = normalize_assist_id(&req.assist_id);

    if let Err(locked_until_ms) =
        state
            .remote_sessions
            .check_assist_rate_limit(ip_str, &normalized_id, now_ms)
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": "assist_rate_limited",
                "message": "Too many failed remote assist attempts; locked temporarily",
                "locked_until_ms": locked_until_ms,
            })),
        )
            .into_response();
    }

    let controller_user_id = resolve_optional_user(&headers, &state);

    let verified = match state
        .db
        .verify_assist_start(&req.assist_id, &req.access_code, now_ms)
    {
        Ok(outcome) => outcome,
        Err(e) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "database_error",
                &e.to_string(),
            );
        }
    };

    let dev = match verified {
        AssistVerifyOutcome::Authorized(dev) => {
            state
                .remote_sessions
                .reset_assist_id_failures(&normalized_id);
            dev
        }
        AssistVerifyOutcome::RateLimited { locked_until_ms } => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": "assist_rate_limited",
                    "message": "Too many failed remote assist attempts; locked temporarily",
                    "locked_until_ms": locked_until_ms,
                })),
            )
                .into_response();
        }
        AssistVerifyOutcome::InvalidCode {
            locked_until_ms: Some(locked_until_ms),
            ..
        } => {
            let _ = state
                .remote_sessions
                .record_assist_id_failure(&normalized_id, now_ms);
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": "assist_rate_limited",
                    "message": "Too many failed remote assist attempts; locked temporarily",
                    "locked_until_ms": locked_until_ms,
                })),
            )
                .into_response();
        }
        // Unified anti-enumeration response for NotFound, AssistDisabled, CodeExpired, and
        // InvalidCode: record failure against `assist_id_limiter` (limit = 5, matching DB) so
        // attempt #5 returns identical 429 regardless of whether `assist_id` exists.
        AssistVerifyOutcome::NotFound
        | AssistVerifyOutcome::AssistDisabled
        | AssistVerifyOutcome::CodeExpired
        | AssistVerifyOutcome::InvalidCode {
            locked_until_ms: None,
            ..
        } => {
            if let Some(locked_until_ms) = state
                .remote_sessions
                .record_assist_id_failure(&normalized_id, now_ms)
            {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({
                        "error": "assist_rate_limited",
                        "message": "Too many failed remote assist attempts; locked temporarily",
                        "locked_until_ms": locked_until_ms,
                    })),
                )
                    .into_response();
            }
            return unified_invalid_assist_credentials_resp();
        }
    };

    let nodes = state
        .computers
        .list_nodes_with_presence(dev.user_id, None, now_ms)
        .unwrap_or_default();
    // Strictly match a `LocalDevice` whose `device_id` equals `dev.device_id`. Only when the
    // assist record uses the legacy `"default"` device_id may we fall back to a `LocalDevice`
    // of the same owner. NEVER fall back to another device or `CloudServer`/`CloudSandbox`.
    let target_node = nodes
        .iter()
        .find(|n| {
            n.kind == ComputerNodeKind::LocalDevice
                && n.device_id.as_deref() == Some(dev.device_id.as_str())
                && n.online
        })
        .or_else(|| {
            nodes.iter().find(|n| {
                n.kind == ComputerNodeKind::LocalDevice
                    && n.device_id.as_deref() == Some(dev.device_id.as_str())
            })
        })
        .or_else(|| {
            if dev.device_id == "default" {
                nodes
                    .iter()
                    .find(|n| n.kind == ComputerNodeKind::LocalDevice && n.online)
                    .or_else(|| {
                        nodes
                            .iter()
                            .find(|n| n.kind == ComputerNodeKind::LocalDevice)
                    })
            } else {
                None
            }
        });

    let target_node_id = target_node
        .map(|n| n.node_id.clone())
        .unwrap_or_else(|| format!("local:{}:{}", dev.user_id, dev.device_id));

    let session_id = format!("rassist_{}", random_hex(16));
    let temp_relay_token = format!("fbrelay_{}", random_hex(24));
    let temp_relay_token_hash = sha256_hex(&temp_relay_token);
    let expires_at_ms = now_ms.saturating_add(ASSIST_RELAY_TOKEN_DEFAULT_TTL_MS);

    let controller_name = req
        .requester_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Remote Assist Guest")
        .to_string();
    let controller_platform = req
        .requester_platform
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("desktop")
        .to_string();
    let controller_id = req
        .requester_device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            if let Some(u) = controller_user_id {
                format!("user:{u}")
            } else {
                format!("assist_guest:{session_id}")
            }
        });

    let _ = state.remote_sessions.register_or_touch(
        &state,
        RemoteSessionCreate {
            session_id: session_id.clone(),
            owner_user_id: dev.user_id,
            controller_user_id,
            controller_kind: RemoteControllerKind::AssistGuest,
            controller_name,
            controller_platform,
            controller_id,
            target_node_id: target_node_id.clone(),
            target_device_id: dev.device_id.clone(),
            mode: req.mode,
            active_tool: Some("assist_pending_consent".to_string()),
            relay_mode: TailnetRelayMode::DerpRelay,
            family_id: None,
            temp_relay_token_hash: Some(temp_relay_token_hash),
            token_expires_at_ms: Some(expires_at_ms),
            consent_status: Some("pending_host_consent".to_string()),
            permissions: Some(RemoteAssistPermissionsDto::default()),
        },
    );

    let resp = AssistStartResponse {
        session_id,
        target_node_id,
        target_device_id: dev.device_id,
        temp_relay_token,
        requires_host_confirm: true,
        expires_at_ms: Some(expires_at_ms),
    };
    (StatusCode::OK, Json(resp)).into_response()
}

/// `POST /api/v1/fabushi/remote/assist/sessions/{session_id}/respond`
pub async fn assist_session_respond(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(req): Json<RemoteAssistRespondRequest>,
) -> Response {
    let perms = req.permissions.unwrap_or_default();
    match state.remote_sessions.respond_assist_consent(
        &state,
        auth.user_id.0,
        &session_id,
        req.accept,
        perms,
    ) {
        Ok(Some(dto)) => (
            StatusCode::OK,
            Json(json!({
                "session": dto,
                "accepted": req.accept,
            })),
        )
            .into_response(),
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "session_not_found",
            "Active remote assist session not found for host",
        ),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
            &e.to_string(),
        ),
    }
}

/// `POST /api/v1/fabushi/remote/sessions/{session_id}/telemetry`
pub async fn remote_session_telemetry(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(mut tel): Json<RemoteSessionTelemetryDto>,
) -> Response {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if token.is_empty() {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Missing Bearer token",
        );
    }

    let now_ms = Utc::now().timestamp_millis();
    let authorized = if token.starts_with("fbrelay_") {
        state
            .db
            .verify_assist_relay_token_at(token, &session_id, now_ms)
            .ok()
            .flatten()
            .is_some()
    } else if let Some(uid) = verify_user_bearer_token(token, &state) {
        state
            .db
            .get_remote_session(&session_id)
            .ok()
            .flatten()
            .is_some_and(|rec| {
                rec.ended_at_ms.is_none()
                    && (rec.owner_user_id == uid.0 || rec.controller_user_id == Some(uid.0))
            })
    } else {
        false
    };

    if !authorized {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Not authorized to report telemetry for this session",
        );
    }

    tel.session_id = session_id.clone();
    let updated = state
        .remote_sessions
        .update_telemetry(&state, &session_id, &tel);
    (
        StatusCode::OK,
        Json(json!({ "updated": updated, "session_id": session_id })),
    )
        .into_response()
}

/// `GET /api/v1/remote/sessions` (and `/api/v1/fabushi/remote/sessions`)
pub async fn remote_sessions_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    let sessions = state.remote_sessions.list_active(&state, auth.user_id.0);
    (StatusCode::OK, Json(RemoteSessionsResponse { sessions })).into_response()
}

/// `POST /api/v1/remote/sessions/disconnect` (and `/api/v1/fabushi/remote/sessions/disconnect`)
pub async fn remote_sessions_disconnect(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<RemoteSessionDisconnectRequest>,
) -> Response {
    let disconnected = state.remote_sessions.disconnect_session(
        &state,
        auth.user_id.0,
        &req.session_id,
        "disconnected_by_host",
    );
    (
        StatusCode::OK,
        Json(json!({ "disconnected": disconnected, "session_id": req.session_id, })),
    )
        .into_response()
}

/// `POST /api/v1/remote/sessions/disconnect-all` (and `/api/v1/fabushi/remote/sessions/disconnect-all`)
pub async fn remote_sessions_disconnect_all(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    let count = state
        .remote_sessions
        .disconnect_all(&state, auth.user_id.0, "user_kill_switch");
    (
        StatusCode::OK,
        Json(json!({ "disconnected_count": count, "kill_switch": true, })),
    )
        .into_response()
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DeviceWebRtcSignalRequest {
    pub sender_device_id: String,
    pub target_device_id: Option<String>,
    pub session_id: Option<String>,
    pub frame: SignalingFrame,
}

/// `POST /api/v1/remote/webrtc/signal` (and `/api/v1/fabushi/remote/webrtc/signal`)
pub async fn remote_webrtc_signal(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<DeviceWebRtcSignalRequest>,
) -> Response {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if token.is_empty() {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Missing Bearer token",
        );
    }

    let now_ms = Utc::now().timestamp_millis();

    if token.starts_with("fbrelay_") {
        let Some(ref sid) = req.session_id else {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_session_id",
                "session_id is required with assist relay token",
            );
        };
        let rec = match state.db.verify_assist_relay_token_at(token, sid, now_ms) {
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
        // Strictly derive guest identity without EVER impersonating `owner_user_id`, and bind
        // both `expected_sender_dev` and `target_device_id` unconditionally to the authorized
        // assist session record on EVERY WebRTC frame (Invite, Offer, Answer, IceCandidate,
        // Ringing, Accept, Hangup).
        let guest_user = rec.controller_user_id.map(UserId).unwrap_or(UserId(0));
        let expected_sender_dev = if !rec.controller_id.trim().is_empty() {
            rec.controller_id.trim().to_string()
        } else {
            format!("assist_guest:{}", rec.session_id)
        };
        if let Some(req_target_dev) = req
            .target_device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if req_target_dev != rec.target_device_id.as_str() {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Assist relay token can only signal the authorized host target_device_id",
                );
            }
        }
        let req_sender_dev = req.sender_device_id.trim();
        if !req_sender_dev.is_empty() && req_sender_dev != expected_sender_dev {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Assist relay token sender_device_id must match the authorized session controller",
            );
        }
        let frame = match req.frame {
            SignalingFrame::Invite {
                call_id,
                from_user,
                to_user,
                is_video,
            } => {
                if to_user != UserId(rec.owner_user_id) {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Assist relay token can only signal the authorized host owner",
                    );
                }
                if req.target_device_id.as_deref().map(str::trim)
                    != Some(rec.target_device_id.as_str())
                {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Assist relay token can only signal the authorized host target_device_id",
                    );
                }
                if from_user == UserId(rec.owner_user_id)
                    && rec.controller_user_id != Some(rec.owner_user_id)
                {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Assist guest cannot impersonate host owner_user_id",
                    );
                }
                SignalingFrame::Invite {
                    call_id,
                    from_user: guest_user,
                    to_user,
                    is_video,
                }
            }
            other => {
                let frame_call_id = match &other {
                    SignalingFrame::Ringing { call_id }
                    | SignalingFrame::Accept { call_id }
                    | SignalingFrame::Offer { call_id, .. }
                    | SignalingFrame::Answer { call_id, .. }
                    | SignalingFrame::IceCandidate { call_id, .. }
                    | SignalingFrame::Hangup { call_id, .. } => call_id.as_str(),
                    SignalingFrame::Invite { call_id, .. } => call_id.as_str(),
                };
                if !state.signaling_hub.is_device_call_bound_to_peer(
                    frame_call_id,
                    UserId(rec.owner_user_id),
                    &rec.target_device_id,
                ) {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Assist relay token can only signal calls bound to the authorized host device",
                    );
                }
                other
            }
        };
        return match state
            .signaling_hub
            .dispatch_device_frame(
                guest_user,
                &expected_sender_dev,
                Some(rec.target_device_id.as_str()),
                frame,
            )
            .await
        {
            Ok(()) => (StatusCode::OK, Json(json!({ "relayed": true }))).into_response(),
            Err(e) => crate::routes::map_telegram_err(e),
        };
    }

    let Some(sender_user) = verify_user_bearer_token(token, &state) else {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Invalid Bearer token",
        );
    };

    if let SignalingFrame::Invite {
        from_user, to_user, ..
    } = &req.frame
    {
        if *from_user != sender_user {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "WebRTC Invite from_user must match authenticated caller",
            );
        }
        if *to_user != sender_user {
            // Cross-account signaling is allowed ONLY when backed by an active, host-approved
            // RemoteSession explicitly connecting these two accounts.
            let sid = req.session_id.as_deref().map(str::trim).unwrap_or("");
            let authorized_cross = !sid.is_empty()
                && state
                    .db
                    .get_remote_session(sid)
                    .ok()
                    .flatten()
                    .is_some_and(|rec| {
                        rec.ended_at_ms.is_none()
                            && rec.consent_status == "approved"
                            && ((rec.owner_user_id == to_user.0
                                && rec.controller_user_id == Some(sender_user.0))
                                || (rec.owner_user_id == sender_user.0
                                    && rec.controller_user_id == Some(to_user.0)))
                    });
            if !authorized_cross {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Cross-account WebRTC device signaling requires an approved remote assist session",
                );
            }
        }
    }

    match state
        .signaling_hub
        .dispatch_device_frame(
            sender_user,
            &req.sender_device_id,
            req.target_device_id.as_deref(),
            req.frame,
        )
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "relayed": true }))).into_response(),
        Err(e) => crate::routes::map_telegram_err(e),
    }
}
