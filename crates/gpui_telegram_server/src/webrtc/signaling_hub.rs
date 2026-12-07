use crate::webrtc::session::ServerCallSession;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Duration, Utc};
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_core::types::{ChatId, UserId};
use gpui_telegram_webrtc::ice::TurnToken;
use gpui_telegram_webrtc::media::AiMediaTap;
use gpui_telegram_webrtc::sfu::{SfuAudioFrame, SfuBridge};
use gpui_telegram_webrtc::signaling::{CallState, SignalingFrame};
use hmac::{Hmac, Mac};
use parking_lot::RwLock;
use sha1::Sha1;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration as StdDuration, Instant};
use tokio::sync::{broadcast, mpsc};

const ENDED_CALL_TTL: StdDuration = StdDuration::from_secs(300);
const STALE_CALL_TTL: StdDuration = StdDuration::from_secs(3600);
const MAX_TRACKED_CALLS: usize = 4_096;
const MAX_SIGNAL_HISTORY_PER_CALL: usize = 128;

/// Identifies a specific signaling endpoint by `(UserId, device_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DevicePeer {
    pub user_id: UserId,
    pub device_id: String,
}

#[derive(Debug, Clone)]
struct DeviceChannelEntry {
    conn_gen: u64,
    tx: mpsc::Sender<SignalingFrame>,
}

/// WebRTC Call Signaling Hub managing 1-on-1 calls, same-account multi-device routing,
/// SFU conference rooms, peer routing, and ephemeral STUN/TURN credential generation.
#[derive(Debug, Default, Clone)]
pub struct SignalingHub {
    sessions: Arc<RwLock<HashMap<String, ServerCallSession>>>,
    user_channels: Arc<RwLock<HashMap<UserId, mpsc::Sender<SignalingFrame>>>>,
    device_channels: Arc<RwLock<HashMap<(UserId, String), DeviceChannelEntry>>>,
    device_routes: Arc<RwLock<HashMap<String, (DevicePeer, DevicePeer)>>>,
    sfu_bridge: Arc<RwLock<SfuBridge>>,
    active_calls: Arc<RwLock<HashMap<String, Vec<SignalingFrame>>>>,
    call_timestamps: Arc<RwLock<HashMap<String, (Instant, Option<Instant>)>>>,
    next_conn_gen: Arc<AtomicU64>,
}

impl SignalingHub {
    /// Creates a new SignalingHub instance.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an active client channel (e.g. from an active WebSocket).
    pub fn register_client(&self, user_id: UserId, tx: mpsc::Sender<SignalingFrame>) {
        self.user_channels.write().insert(user_id, tx);
    }

    /// Unregisters an active client channel upon disconnect.
    pub fn unregister_client(&self, user_id: UserId) {
        self.user_channels.write().remove(&user_id);
    }

    /// Registers a device-addressed client channel so multiple devices on the same
    /// user account can route WebRTC signaling independently.
    pub fn register_device_client(
        &self,
        user_id: UserId,
        device_id: impl Into<String>,
        tx: mpsc::Sender<SignalingFrame>,
    ) {
        let _ = self.register_device_client_gen(user_id, device_id, tx);
    }

    /// Registers a device-addressed client channel and returns a monotonic connection generation
    /// token for race-free unregistration on WebSocket disconnect.
    pub fn register_device_client_gen(
        &self,
        user_id: UserId,
        device_id: impl Into<String>,
        tx: mpsc::Sender<SignalingFrame>,
    ) -> u64 {
        let conn_gen = self.next_conn_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let dev = device_id.into().trim().to_string();
        if dev.is_empty() {
            self.register_client(user_id, tx);
            return conn_gen;
        }
        self.device_channels
            .write()
            .insert((user_id, dev), DeviceChannelEntry { conn_gen, tx });
        conn_gen
    }

    /// Unregisters a device-addressed client channel upon disconnect. If `expected_gen` is
    /// provided, only removes the entry when its generation matches (avoiding clobbering a
    /// newer reconnected WebSocket).
    pub fn unregister_device_client(
        &self,
        user_id: UserId,
        device_id: &str,
        expected_gen: Option<u64>,
    ) {
        let dev = device_id.trim();
        if dev.is_empty() {
            return;
        }
        let key = (user_id, dev.to_string());
        let mut channels = self.device_channels.write();
        let should_remove = match (channels.get(&key), expected_gen) {
            (Some(entry), Some(conn_gen)) => entry.conn_gen == conn_gen,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if should_remove {
            channels.remove(&key);
        }
    }

    /// Returns true if `(user_id, device_id)` currently has an active signaling channel.
    pub fn is_device_registered(&self, user_id: UserId, device_id: &str) -> bool {
        let dev = device_id.trim();
        if dev.is_empty() {
            return false;
        }
        self.device_channels
            .read()
            .get(&(user_id, dev.to_string()))
            .is_some_and(|e| !e.tx.is_closed())
    }

    /// Returns true if `call_id` currently routes to or from `(expected_user_id, expected_device_id)`.
    pub fn is_device_call_bound_to_peer(
        &self,
        call_id: &str,
        expected_user_id: UserId,
        expected_device_id: &str,
    ) -> bool {
        let target = DevicePeer {
            user_id: expected_user_id,
            device_id: expected_device_id.trim().to_string(),
        };
        self.device_routes
            .read()
            .get(call_id)
            .is_some_and(|(caller, callee)| *caller == target || *callee == target)
    }

    /// Evicts ended calls past `ENDED_CALL_TTL`, stale calls past `STALE_CALL_TTL`, and bounds
    /// total tracked calls to `MAX_TRACKED_CALLS`.
    pub fn prune_expired_calls(&self) {
        self.prune_expired_calls_with_ttl(ENDED_CALL_TTL, STALE_CALL_TTL);
    }

    pub fn prune_expired_calls_with_ttl(
        &self,
        ended_ttl: StdDuration,
        stale_ttl: StdDuration,
    ) {
        let now = Instant::now();
        let mut to_evict: Vec<String> = {
            let ts = self.call_timestamps.read();
            ts.iter()
                .filter_map(|(cid, (touched, ended))| {
                    let is_expired = ended
                        .is_some_and(|e| now.saturating_duration_since(e) >= ended_ttl)
                        || now.saturating_duration_since(*touched) >= stale_ttl;
                    if is_expired {
                        Some(cid.clone())
                    } else {
                        None
                    }
                })
                .collect()
        };

        let total_sessions = self.sessions.read().len();
        if total_sessions.saturating_sub(to_evict.len()) >= MAX_TRACKED_CALLS {
            let mut entries: Vec<(String, Instant, bool)> = self
                .call_timestamps
                .read()
                .iter()
                .map(|(k, (t, e))| (k.clone(), *t, e.is_some()))
                .collect();
            // Evict ended calls first, then oldest touched.
            entries.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
            let need = (total_sessions + 1).saturating_sub(MAX_TRACKED_CALLS);
            for (cid, _, _) in entries.into_iter().take(need) {
                to_evict.push(cid);
            }
        }

        if to_evict.is_empty() {
            return;
        }
        let mut sessions = self.sessions.write();
        let mut routes = self.device_routes.write();
        let mut history = self.active_calls.write();
        let mut ts = self.call_timestamps.write();
        for cid in to_evict {
            sessions.remove(&cid);
            routes.remove(&cid);
            history.remove(&cid);
            ts.remove(&cid);
        }
    }

    fn touch_call(&self, call_id: &str, ended: bool) {
        let now = Instant::now();
        let mut ts = self.call_timestamps.write();
        let entry = ts.entry(call_id.to_string()).or_insert((now, None));
        entry.0 = now;
        if ended {
            entry.1 = Some(now);
        }
    }

    /// Dispatches a device-addressed signaling frame supporting same-account multi-device WebRTC.
    pub async fn dispatch_device_frame(
        &self,
        sender_user: UserId,
        sender_device_id: &str,
        target_device_id: Option<&str>,
        frame: SignalingFrame,
    ) -> Result<()> {
        let sender_dev = sender_device_id.trim().to_string();
        if sender_dev.is_empty() {
            return Err(TelegramError::Validation(
                "sender_device_id is required for device signaling".into(),
            ));
        }
        let sender_peer = DevicePeer {
            user_id: sender_user,
            device_id: sender_dev.clone(),
        };

        match frame {
            SignalingFrame::Invite {
                ref call_id,
                from_user,
                to_user,
                is_video,
            } => {
                if from_user != sender_user {
                    return Err(TelegramError::PermissionDenied(
                        "Sender ID mismatch on invite".into(),
                    ));
                }
                let target_dev = target_device_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .ok_or_else(|| {
                        TelegramError::Validation(
                            "target_device_id is required for device-addressed invite".into(),
                        )
                    })?;

                if from_user == to_user && sender_dev == target_dev {
                    return Err(TelegramError::Validation(
                        "Cannot establish WebRTC signaling to the same device".into(),
                    ));
                }

                self.prune_expired_calls();

                let target_peer = DevicePeer {
                    user_id: to_user,
                    device_id: target_dev,
                };
                {
                    let mut sessions = self.sessions.write();
                    if let Some(existing) = sessions.get(call_id) {
                        if existing.state() != CallState::Ended {
                            return Err(TelegramError::PermissionDenied(format!(
                                "Call session `{call_id}` is already active and cannot be hijacked"
                            )));
                        }
                    }
                    let session =
                        ServerCallSession::new(call_id.clone(), from_user, to_user, is_video);
                    sessions.insert(call_id.clone(), session);
                    self.device_routes
                        .write()
                        .insert(call_id.clone(), (sender_peer, target_peer.clone()));
                }
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_device(&target_peer, frame).await?;
            }
            SignalingFrame::Ringing { ref call_id } => {
                let target = {
                    let (caller_peer, callee_peer) = self
                        .device_routes
                        .read()
                        .get(call_id)
                        .cloned()
                        .ok_or_else(|| {
                            TelegramError::NotFound(format!("Call session {call_id} not found"))
                        })?;
                    if callee_peer != sender_peer {
                        return Err(TelegramError::PermissionDenied(
                            "Only target callee device can acknowledge ringing".into(),
                        ));
                    }
                    let mut sessions = self.sessions.write();
                    let session = sessions.get_mut(call_id).ok_or_else(|| {
                        TelegramError::NotFound(format!("Call session {call_id} not found"))
                    })?;
                    session.transition_to(CallState::Ringing)?;
                    caller_peer
                };
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_device(&target, frame).await?;
            }
            SignalingFrame::Accept { ref call_id } => {
                let target = {
                    let (caller_peer, callee_peer) = self
                        .device_routes
                        .read()
                        .get(call_id)
                        .cloned()
                        .ok_or_else(|| {
                            TelegramError::NotFound(format!("Call session {call_id} not found"))
                        })?;
                    if callee_peer != sender_peer {
                        return Err(TelegramError::PermissionDenied(
                            "Only target callee device can accept call".into(),
                        ));
                    }
                    let mut sessions = self.sessions.write();
                    let session = sessions.get_mut(call_id).ok_or_else(|| {
                        TelegramError::NotFound(format!("Call session {call_id} not found"))
                    })?;
                    session.transition_to(CallState::Connecting)?;
                    caller_peer
                };
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_device(&target, frame).await?;
            }
            SignalingFrame::Offer {
                ref call_id,
                ref sdp,
            } => {
                let target = {
                    let (caller_peer, callee_peer) = self
                        .device_routes
                        .read()
                        .get(call_id)
                        .cloned()
                        .ok_or_else(|| {
                            TelegramError::NotFound(format!("Call session {call_id} not found"))
                        })?;
                    let other = counterpart_device(&caller_peer, &callee_peer, &sender_peer)?;
                    let mut sessions = self.sessions.write();
                    let session = sessions.get_mut(call_id).ok_or_else(|| {
                        TelegramError::NotFound(format!("Call session {call_id} not found"))
                    })?;
                    session.sdp_offer = Some(sdp.clone());
                    other
                };
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_device(&target, frame).await?;
            }
            SignalingFrame::Answer {
                ref call_id,
                ref sdp,
            } => {
                let target = {
                    let (caller_peer, callee_peer) = self
                        .device_routes
                        .read()
                        .get(call_id)
                        .cloned()
                        .ok_or_else(|| {
                            TelegramError::NotFound(format!("Call session {call_id} not found"))
                        })?;
                    let other = counterpart_device(&caller_peer, &callee_peer, &sender_peer)?;
                    let mut sessions = self.sessions.write();
                    let session = sessions.get_mut(call_id).ok_or_else(|| {
                        TelegramError::NotFound(format!("Call session {call_id} not found"))
                    })?;
                    session.sdp_answer = Some(sdp.clone());
                    session.transition_to(CallState::Connected)?;
                    other
                };
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_device(&target, frame).await?;
            }
            SignalingFrame::IceCandidate { ref call_id, .. } => {
                let target = {
                    let (caller_peer, callee_peer) = self
                        .device_routes
                        .read()
                        .get(call_id)
                        .cloned()
                        .ok_or_else(|| {
                            TelegramError::NotFound(format!("Call session {call_id} not found"))
                        })?;
                    counterpart_device(&caller_peer, &callee_peer, &sender_peer)?
                };
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_device(&target, frame).await?;
            }
            SignalingFrame::Hangup {
                ref call_id,
                ref reason,
            } => {
                let target = {
                    let route_opt = self.device_routes.read().get(call_id).cloned();
                    if let Some((caller_peer, callee_peer)) = route_opt {
                        let other = counterpart_device(&caller_peer, &callee_peer, &sender_peer)?;
                        let mut sessions = self.sessions.write();
                        if let Some(session) = sessions.get_mut(call_id) {
                            let _ = session.transition_to(CallState::Ended);
                            session.end_reason = Some(reason.clone());
                        }
                        Some(other)
                    } else {
                        None
                    }
                };
                self.touch_call(call_id, true);
                self.record_signal(call_id, frame.clone());
                if let Some(peer) = target {
                    let _ = self.relay_to_device(&peer, frame).await;
                }
                self.prune_expired_calls();
            }
        }
        Ok(())
    }

    /// Dispatches an incoming signaling frame, advances Call FSM, and relays to the counterpart peer.
    pub async fn dispatch_frame(&self, sender_id: UserId, frame: SignalingFrame) -> Result<()> {
        match frame {
            SignalingFrame::Invite {
                ref call_id,
                from_user,
                to_user,
                is_video,
            } => {
                if from_user != sender_id {
                    return Err(TelegramError::PermissionDenied(
                        "Sender ID mismatch on invite".into(),
                    ));
                }
                if from_user == to_user {
                    return Err(TelegramError::Validation("Cannot call self".into()));
                }

                self.prune_expired_calls();
                {
                    let mut sessions = self.sessions.write();
                    if let Some(existing) = sessions.get(call_id) {
                        if existing.state() != CallState::Ended {
                            return Err(TelegramError::PermissionDenied(format!(
                                "Call session `{call_id}` is already active"
                            )));
                        }
                    }
                    let session =
                        ServerCallSession::new(call_id.clone(), from_user, to_user, is_video);
                    sessions.insert(call_id.clone(), session);
                }
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());

                self.relay_to_user(to_user, frame).await?;
            }
            SignalingFrame::Ringing { ref call_id } => {
                let caller = {
                    let mut sessions = self.sessions.write();
                    let session = sessions.get_mut(call_id).ok_or_else(|| {
                        TelegramError::NotFound(format!("Call session {call_id} not found"))
                    })?;
                    if session.callee() != sender_id {
                        return Err(TelegramError::PermissionDenied(
                            "Only callee can acknowledge ringing".into(),
                        ));
                    }
                    session.transition_to(CallState::Ringing)?;
                    session.caller()
                };
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_user(caller, frame).await?;
            }
            SignalingFrame::Accept { ref call_id } => {
                let caller = {
                    let mut sessions = self.sessions.write();
                    let session = sessions.get_mut(call_id).ok_or_else(|| {
                        TelegramError::NotFound(format!("Call session {call_id} not found"))
                    })?;
                    if session.callee() != sender_id {
                        return Err(TelegramError::PermissionDenied(
                            "Only callee can accept call".into(),
                        ));
                    }
                    session.transition_to(CallState::Connecting)?;
                    session.caller()
                };
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_user(caller, frame).await?;
            }
            SignalingFrame::Offer {
                ref call_id,
                ref sdp,
            } => {
                let peer = {
                    let mut sessions = self.sessions.write();
                    let session = sessions.get_mut(call_id).ok_or_else(|| {
                        TelegramError::NotFound(format!("Call session {call_id} not found"))
                    })?;
                    session.sdp_offer = Some(sdp.clone());
                    session.peer_of(sender_id)?
                };
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_user(peer, frame).await?;
            }
            SignalingFrame::Answer {
                ref call_id,
                ref sdp,
            } => {
                let peer = {
                    let mut sessions = self.sessions.write();
                    let session = sessions.get_mut(call_id).ok_or_else(|| {
                        TelegramError::NotFound(format!("Call session {call_id} not found"))
                    })?;
                    session.sdp_answer = Some(sdp.clone());
                    session.transition_to(CallState::Connected)?;
                    session.peer_of(sender_id)?
                };
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_user(peer, frame).await?;
            }
            SignalingFrame::IceCandidate { ref call_id, .. } => {
                let peer = {
                    let sessions = self.sessions.read();
                    let session = sessions.get(call_id).ok_or_else(|| {
                        TelegramError::NotFound(format!("Call session {call_id} not found"))
                    })?;
                    session.peer_of(sender_id)?
                };
                self.touch_call(call_id, false);
                self.record_signal(call_id, frame.clone());
                self.relay_to_user(peer, frame).await?;
            }
            SignalingFrame::Hangup {
                ref call_id,
                ref reason,
            } => {
                let peer = {
                    let mut sessions = self.sessions.write();
                    if let Some(session) = sessions.get_mut(call_id) {
                        let _ = session.transition_to(CallState::Ended);
                        session.end_reason = Some(reason.clone());
                        session.peer_of(sender_id).ok()
                    } else {
                        None
                    }
                };
                self.touch_call(call_id, true);
                self.record_signal(call_id, frame.clone());
                if let Some(peer_id) = peer {
                    let _ = self.relay_to_user(peer_id, frame).await;
                }
                self.prune_expired_calls();
            }
        }
        Ok(())
    }

    /// Records signaling history for a call ID (retains backward compatibility, bounded).
    pub fn record_signal(&self, call_id: &str, frame: SignalingFrame) {
        let mut active = self.active_calls.write();
        let vec = active.entry(call_id.to_string()).or_default();
        if vec.len() >= MAX_SIGNAL_HISTORY_PER_CALL {
            vec.remove(0);
        }
        vec.push(frame);
    }

    /// Retrieves session snapshot if existing.
    pub fn get_session(&self, call_id: &str) -> Option<ServerCallSession> {
        self.sessions.read().get(call_id).cloned()
    }

    /// Adds a user to an SFU conference room.
    pub fn join_sfu_room(&self, chat_id: ChatId, user_id: UserId) {
        self.sfu_bridge.write().join_room(chat_id, user_id);
    }

    /// Removes a user from an SFU conference room.
    pub fn leave_sfu_room(&self, chat_id: ChatId, user_id: UserId) {
        self.sfu_bridge.write().leave_room(chat_id, user_id);
    }

    /// Returns the list of subscribers currently joined to an SFU conference room.
    pub fn get_sfu_subscribers(&self, chat_id: ChatId) -> Vec<UserId> {
        self.sfu_bridge.read().get_subscribers(chat_id).to_vec()
    }

    /// Attaches an `AiMediaTap` to an SFU conference / AI call room.
    pub fn attach_ai_tap(&self, chat_id: ChatId, tap: Arc<dyn AiMediaTap>) {
        self.sfu_bridge.write().attach_ai_tap(chat_id, tap);
    }

    /// Detaches any `AiMediaTap` from an SFU room.
    pub fn detach_ai_tap(&self, chat_id: ChatId) {
        self.sfu_bridge.write().detach_ai_tap(chat_id);
    }

    /// Retrieves the `AiMediaTap` attached to an SFU room, if any.
    pub fn get_ai_tap(&self, chat_id: ChatId) -> Option<Arc<dyn AiMediaTap>> {
        self.sfu_bridge.read().get_ai_tap(chat_id)
    }

    /// Subscribes to decoded PCM audio frames routed through an SFU room.
    pub fn subscribe_room_audio(&self, chat_id: ChatId) -> broadcast::Receiver<SfuAudioFrame> {
        self.sfu_bridge.write().subscribe_room_audio(chat_id)
    }

    /// Routes an incoming PCM frame through the SFU room's `AiMediaTap` and room subscribers.
    pub fn route_incoming_pcm(
        &self,
        chat_id: ChatId,
        sender_id: UserId,
        pcm: &[i16],
        sample_rate: u32,
        channels: u16,
    ) {
        self.sfu_bridge
            .read()
            .route_incoming_pcm(chat_id, sender_id, pcm, sample_rate, channels);
    }

    /// Routes an outgoing AI TTS PCM frame through the SFU room's `AiMediaTap` and room subscribers.
    pub fn route_outgoing_tts_pcm(
        &self,
        chat_id: ChatId,
        bot_user_id: UserId,
        pcm: &[i16],
        sample_rate: u32,
        channels: u16,
    ) {
        self.sfu_bridge.read().route_outgoing_tts_pcm(
            chat_id,
            bot_user_id,
            pcm,
            sample_rate,
            channels,
        );
    }

    /// Relays a frame directly to a connected client channel.
    async fn relay_to_user(&self, target_user: UserId, frame: SignalingFrame) -> Result<()> {
        let tx = {
            self.user_channels
                .read()
                .get(&target_user)
                .cloned()
                .or_else(|| {
                    self.device_channels
                        .read()
                        .iter()
                        .find(|((uid, _), entry)| *uid == target_user && !entry.tx.is_closed())
                        .map(|(_, entry)| entry.tx.clone())
                })
        };
        if let Some(sender) = tx {
            sender.send(frame).await.map_err(|_| {
                TelegramError::Internal("Client signaling channel disconnected".into())
            })?;
            Ok(())
        } else {
            Err(TelegramError::NotFound(format!(
                "User {target_user} is offline"
            )))
        }
    }

    /// Relays a frame strictly to a specific `(UserId, device_id)` endpoint.
    async fn relay_to_device(&self, target: &DevicePeer, frame: SignalingFrame) -> Result<()> {
        let tx = {
            self.device_channels
                .read()
                .get(&(target.user_id, target.device_id.clone()))
                .map(|entry| entry.tx.clone())
        };
        if let Some(sender) = tx {
            sender.send(frame).await.map_err(|_| {
                TelegramError::Internal("Device signaling channel disconnected".into())
            })?;
            Ok(())
        } else {
            Err(TelegramError::NotFound(format!(
                "Device ({}, {}) is offline",
                target.user_id, target.device_id
            )))
        }
    }
}

fn counterpart_device(
    caller: &DevicePeer,
    callee: &DevicePeer,
    sender: &DevicePeer,
) -> Result<DevicePeer> {
    if sender == caller {
        Ok(callee.clone())
    } else if sender == callee {
        Ok(caller.clone())
    } else {
        Err(TelegramError::PermissionDenied(format!(
            "Device ({}, {}) is not a participant in this signaling session",
            sender.user_id, sender.device_id
        )))
    }
}

type HmacSha1 = Hmac<Sha1>;

/// Computes RFC 2104 / coturn REST API HMAC-SHA1 (20 bytes).
fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut mac = HmacSha1::new_from_slice(key).expect("HMAC-SHA1 accepts keys of any length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

/// Generates RFC 5389 / RFC 5766 / coturn REST API ephemeral STUN/TURN credentials
/// (`credential = base64(HMAC-SHA1(turn_secret, "{expiry}:{user_id}"))`).
pub fn generate_turn_token(
    user_id: UserId,
    turn_secret: &str,
    turn_uris: Vec<String>,
    ttl_hours: i64,
) -> TurnToken {
    let expires_at: DateTime<Utc> = Utc::now() + Duration::hours(ttl_hours);
    let username = format!("{}:{}", expires_at.timestamp(), user_id.raw());
    let mac = hmac_sha1(turn_secret.as_bytes(), username.as_bytes());
    let credential = BASE64.encode(mac);

    TurnToken {
        username,
        credential,
        uris: turn_uris,
        expires_at,
    }
}
