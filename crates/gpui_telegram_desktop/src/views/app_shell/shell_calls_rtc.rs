use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use gpui::{AppContext, AsyncApp, Context, Entity, WeakEntity};
use gpui_telegram_agent::{TalkCoordinator, TalkSessionState};
use gpui_telegram_client::net::RichSendMessageRequest;
use gpui_telegram_client::net::hermes_client::{HermesCallInviteRequest, HermesTalkTurnRequest};
use gpui_telegram_client::net::m2_dtos::{
    CreateGroupCallRequest, GroupCallStateDto, JoinGroupCallRequest,
    MuteGroupCallParticipantRequest,
};
use gpui_telegram_media::media::audio::media_audio::PlayerState;
use gpui_telegram_media::media::audio::wav::decode_wav_pcm;
use gpui_telegram_proto::contracts::features::{CallInviteRequest, CallSignalRequest};
use gpui_telegram_proto::message::{MessageContent as ProtoMessageContent, VoiceItem};
use gpui_telegram_proto::sync::GroupCallParticipantDto;
use gpui_telegram_webrtc::calls::group::{CallsGroupController, CallsGroupSpeakRequestsQueue};
use gpui_telegram_webrtc::calls::{
    PeerConnectionState, PeerTransportConfig, TransportMode, VideoFrameData, WebRtcPeerTransport,
    compute_sdp_pair_emoji_fingerprint, parse_turn_tokens_from_json,
};
use gpui_telegram_webrtc::media::{AiMediaTap, DefaultAiMediaTap};
use gpui_telegram_webrtc::{SignalingFrame, WebRtcCallEngine};
use serde_json::json;

use crate::i18n::tr_str;
use crate::views::CallOverlay;
use crate::views::app_shell::shell_actions::{
    calls_to_modal_logs, peer_avatar_color, resolve_active_target_chat_id,
};
use crate::views::app_shell::shell_state::reconcile_stage_message_list;
use crate::views::app_shell::shell_truth::{ClientCallFence, derive_initials};
use crate::views::call_overlay::{GroupCallParticipantTile, TalkModeState};
use crate::views::composer::voice_gesture::VoiceGestureState;
use crate::views::nav_rail::NavDestination;
use crate::views::shell::AppShell;
use crate::views::stage::cards::{
    DeliveryStatus, MessageContent, MessageDirection, MessageItemModel,
};

fn is_headless_audio_test_env() -> bool {
    std::env::var("GPUI_OFFLINE_TEST").ok().as_deref() == Some("1")
        || std::env::var("GPUI_MINIAPP_HEADLESS_CHILD").ok().as_deref() == Some("1")
        || cfg!(test)
}

#[cfg(target_os = "macos")]
mod macos_mic_tcc {
    use std::ffi::c_void;

    unsafe extern "C" {
        fn fabushi_macos_microphone_auth_status() -> i32;
        fn fabushi_macos_request_microphone_access(
            callback: extern "C" fn(granted: i32, ctx: *mut c_void),
            ctx: *mut c_void,
        );
        fn fabushi_macos_open_microphone_settings();
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MicAuthStatus {
        NotDetermined,
        Restricted,
        Denied,
        Authorized,
    }

    pub fn current_status() -> MicAuthStatus {
        match unsafe { fabushi_macos_microphone_auth_status() } {
            1 => MicAuthStatus::Restricted,
            2 => MicAuthStatus::Denied,
            3 => MicAuthStatus::Authorized,
            _ => MicAuthStatus::NotDetermined,
        }
    }

    pub fn open_settings() {
        unsafe { fabushi_macos_open_microphone_settings() };
    }

    extern "C" fn request_access_trampoline(granted: i32, ctx: *mut c_void) {
        if ctx.is_null() {
            return;
        }
        let tx = unsafe { Box::from_raw(ctx as *mut tokio::sync::oneshot::Sender<bool>) };
        let _ = tx.send(granted != 0);
    }

    pub fn request_access_async() -> tokio::sync::oneshot::Receiver<bool> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let raw_ctx = Box::into_raw(Box::new(tx)) as *mut c_void;
        unsafe { fabushi_macos_request_microphone_access(request_access_trampoline, raw_ctx) };
        rx
    }
}

mod macos_speech_stt {
    use std::path::Path;

    #[cfg(target_os = "macos")]
    mod imp {
        use std::ffi::{CStr, CString, c_char, c_void};
        use std::path::Path;

        unsafe extern "C" {
            fn fabushi_macos_transcribe_audio_file(
                audio_path_utf8: *const c_char,
                locale_hint_utf8: *const c_char,
                timeout_ms: i32,
                callback: extern "C" fn(
                    transcript_utf8: *const c_char,
                    error_utf8: *const c_char,
                    ctx: *mut c_void,
                ),
                ctx: *mut c_void,
            );
        }

        extern "C" fn transcribe_trampoline(
            transcript_utf8: *const c_char,
            _error_utf8: *const c_char,
            ctx: *mut c_void,
        ) {
            if ctx.is_null() {
                return;
            }
            let tx = unsafe { Box::from_raw(ctx as *mut tokio::sync::oneshot::Sender<Option<String>>) };
            let out = if !transcript_utf8.is_null() {
                unsafe { CStr::from_ptr(transcript_utf8) }
                    .to_str()
                    .ok()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            } else {
                None
            };
            let _ = tx.send(out);
        }

        pub async fn transcribe_wav_file(
            path: &Path,
            locale_hint: Option<&str>,
            timeout_ms: i32,
        ) -> Option<String> {
            let path_str = path.to_str()?;
            let c_path = CString::new(path_str).ok()?;
            let c_locale = locale_hint
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| CString::new(s).ok());
            let (tx, rx) = tokio::sync::oneshot::channel();
            let raw_ctx = Box::into_raw(Box::new(tx)) as *mut c_void;
            unsafe {
                fabushi_macos_transcribe_audio_file(
                    c_path.as_ptr(),
                    c_locale.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                    timeout_ms,
                    transcribe_trampoline,
                    raw_ctx,
                );
            }
            let wait_ms = (timeout_ms.clamp(2000, 15000) as u64).saturating_add(1500);
            tokio::time::timeout(std::time::Duration::from_millis(wait_ms), rx)
                .await
                .ok()
                .and_then(|res| res.ok())
                .flatten()
        }
    }

    pub async fn transcribe_wav_file(
        path: &Path,
        locale_hint: Option<&str>,
        timeout_ms: i32,
    ) -> Option<String> {
        #[cfg(target_os = "macos")]
        {
            imp::transcribe_wav_file(path, locale_hint, timeout_ms).await
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (path, locale_hint, timeout_ms);
            None
        }
    }
}

enum LiveTransportEvent {
    IceCandidate {
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    StateChanged(PeerConnectionState),
    RemoteAudio {
        samples: Vec<i16>,
        sample_rate: u32,
        channels: u16,
    },
    RemoteVideo(VideoFrameData),
}

async fn send_call_lifecycle_with_fallback(
    fence: &ClientCallFence,
    call_id: &str,
    action: &str,
    peer_id: Option<u64>,
) {
    let ok = match action {
        "accept" => fence
            .client
            .call_accept_with_token(&fence.token, fence.client_epoch, call_id)
            .await
            .is_ok(),
        "decline" => fence
            .client
            .call_decline_with_token(&fence.token, fence.client_epoch, call_id)
            .await
            .is_ok(),
        _ => fence
            .client
            .call_hangup_with_token(&fence.token, fence.client_epoch, call_id)
            .await
            .is_ok(),
    };
    if !ok {
        let _ = fence
            .client
            .send_call_signal_with_token(
                &fence.token,
                fence.client_epoch,
                CallSignalRequest {
                    call_id: call_id.to_string(),
                    signal_type: action.to_string(),
                    sdp: None,
                    candidate: None,
                    sdp_mid: None,
                    sdp_mline_index: None,
                    reason: Some(action.to_string()),
                },
                peer_id,
            )
            .await;
    }
}

impl AppShell {
    fn build_session_fence(&self) -> Option<(u64, ClientCallFence)> {
        let uid = self.session_sync.user_id?;
        let fence = self.capture_client_fence()?;
        Some((uid, fence))
    }

    fn clear_non_call_overlays(&mut self) {
        self.overlays.computer_overlay = None;
        self.overlays.media_viewer_overlay = None;
        self.overlays.iv_viewer_overlay = None;
    }

    fn reset_talk_session_flags(&mut self) {
        self.rtc_talk.active_talk_session_is_ai = false;
        self.rtc_talk.active_talk_bot_chat_id = None;
        self.rtc_talk.active_talk_session_id = None;
    }

    pub fn is_chat_bot(&self, chat_id: u64, cx: &gpui::App) -> bool {
        if let Some(rc) = self.session_sync.rich_chats_by_id.get(&chat_id) {
            if rc.is_bot {
                return true;
            }
        }
        let sb = self.sidebar.read(cx);
        if sb.bot_ids.contains(&chat_id) {
            return true;
        }
        if sb.dialogs.iter().any(|d| {
            d.id == chat_id
                && (d.folder == "Bots"
                    || d.peer_name.contains("Bot")
                    || d.peer_name.contains("Autonomous Agent"))
        }) {
            return true;
        }
        let st = self.stage.read(cx);
        st.active_chat_id == Some(chat_id)
            && (st.chat_title.contains("Bot")
                || st.chat_title.contains("Autonomous Agent")
                || (700_000_000..750_000_000).contains(&chat_id))
    }

    pub fn is_active_chat_bot(&self, cx: &gpui::App) -> bool {
        let Some(chat_id) = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        ) else {
            return false;
        };
        self.is_chat_bot(chat_id, cx)
    }

    pub fn is_chat_group_or_channel(&self, chat_id: u64, cx: &gpui::App) -> bool {
        if let Some(rc) = self.session_sync.rich_chats_by_id.get(&chat_id) {
            if rc.is_group || rc.is_channel {
                return true;
            }
        }
        let sb = self.sidebar.read(cx);
        sb.dialogs
            .iter()
            .any(|d| d.id == chat_id && (d.folder == "Groups" || d.folder == "Channels"))
    }

    pub fn current_peer_user_id(&self, cx: &gpui::App) -> Option<u64> {
        let chat_id = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        )?;
        if let Some(pid) = self.session_sync.chat_peer_user_ids.get(&chat_id).copied() {
            if pid > 0 {
                return Some(pid);
            }
        }
        if let Some(rc) = self.session_sync.rich_chats_by_id.get(&chat_id) {
            if let Some(pid) = rc.peer_user_id {
                if pid > 0 {
                    return Some(pid);
                }
            }
            if rc.is_group || rc.is_channel {
                return None;
            }
        }
        if let Some(contact) = self
            .session_sync
            .contacts_list
            .iter()
            .find(|c| c.chat_id == Some(chat_id as i64) || c.user_id == chat_id)
        {
            return Some(contact.user_id);
        }
        if (700_000_000..750_000_000).contains(&chat_id) {
            return Some(777000);
        }
        let sb = self.sidebar.read(cx);
        if let Some(d) = sb.dialogs.iter().find(|d| d.id == chat_id) {
            if d.folder == "Groups" || d.folder == "Channels" {
                return None;
            }
        }
        if self.is_chat_bot(chat_id, cx) {
            return Some(chat_id);
        }
        None
    }

    pub fn sync_calls_history(&mut self, cx: &mut Context<Self>) {
        let Some((_, fence)) = self.build_session_fence() else {
            return;
        };
        self.panel_state.calls_loading = true;
        self.panel_state.calls_error = None;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .list_calls_with_token(&fence.token, fence.client_epoch)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.panel_state.calls_loading = false;
                shell.panel_state.calls_loaded = true;
                match res {
                    Ok(calls) => {
                        shell.panel_state.calls_error = None;
                        let logs = calls_to_modal_logs(
                            &calls,
                            &shell.session_sync.contacts_list,
                            shell.active_lang_id(),
                        );
                        shell
                            .modal_container
                            .update(cx, |m, _| m.dialog.sync_calls(logs));
                        shell.panel_state.calls = calls;
                    }
                    Err(err) => {
                        shell.panel_state.calls_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn bind_talk_overlay_observer(
        &self,
        overlay: &Entity<CallOverlay>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            overlay,
            |shell: &mut AppShell, ov: Entity<CallOverlay>, cx: &mut Context<AppShell>| {
                let (
                    should_close,
                    pending_hangup,
                    rating_opt,
                    pending_accept,
                    pending_decline,
                    mute_chg,
                    cam_chg,
                    screen_chg,
                    speaker_chg,
                    out_dev_chg,
                    hand_chg,
                    mute_peer_chg,
                ) = ov.update(cx, |o, _| {
                    let ph = std::mem::take(&mut o.pending_hangup);
                    let pa = std::mem::take(&mut o.pending_accept);
                    let pd = std::mem::take(&mut o.pending_decline);
                    (
                        o.should_close,
                        ph,
                        o.take_rating_submission(),
                        pa,
                        pd,
                        o.pending_mute_change.take(),
                        o.pending_camera_change.take(),
                        o.pending_screen_share_change.take(),
                        o.pending_speaker_change.take(),
                        o.pending_output_device_change.take(),
                        o.pending_raise_hand_change.take(),
                        o.pending_mute_participant.take(),
                    )
                });

                if pending_accept {
                    shell.accept_incoming_webrtc_call(cx);
                }
                if pending_decline {
                    shell.decline_incoming_webrtc_call(cx);
                    return;
                }
                if let Some(muted) = mute_chg {
                    if let Some(tx) = shell.rtc_talk.live_call_transport.as_ref() {
                        tx.set_audio_muted(muted);
                    }
                    if let Some(tx) = shell.rtc_talk.ai_peer_transport.as_ref() {
                        tx.set_audio_muted(muted);
                    }
                    if let Some(cid) = shell.rtc_talk.active_group_call_chat_id {
                        shell.dispatch_group_call_mute(cid, None, muted, cx);
                    }
                }
                if let Some(enabled) = cam_chg {
                    if let Some(tx) = shell.rtc_talk.live_call_transport.as_ref() {
                        tx.set_video_enabled(enabled);
                    }
                    if let Some(tx) = shell.rtc_talk.ai_peer_transport.as_ref() {
                        tx.set_video_enabled(enabled);
                    }
                }
                if let Some(enabled) = screen_chg {
                    if let Some(tx) = shell.rtc_talk.live_call_transport.as_ref() {
                        tx.set_screen_sharing(enabled);
                    }
                    if let Some(cid) = shell.rtc_talk.active_group_call_chat_id {
                        shell.dispatch_group_call_screen_share(cid, enabled, cx);
                    }
                }
                if let Some(speaker_on) = speaker_chg {
                    if let Some(tx) = shell.rtc_talk.live_call_transport.as_ref() {
                        tx.set_speaker_muted(!speaker_on);
                    }
                    shell
                        .rtc_talk
                        .audio_player
                        .set_volume(if speaker_on { 1.0 } else { 0.0 });
                }
                if let Some(dev) = out_dev_chg {
                    shell.rtc_talk.active_output_device = Some(dev);
                }
                if let Some(raised) = hand_chg {
                    if let Some(cid) = shell.rtc_talk.active_group_call_chat_id {
                        shell.dispatch_group_call_raise_hand(cid, raised, cx);
                    }
                }
                if let Some((target_uid, muted)) = mute_peer_chg {
                    if let Some(cid) = shell.rtc_talk.active_group_call_chat_id {
                        shell.dispatch_group_call_mute(cid, Some(target_uid), muted, cx);
                    }
                }
                if let Some(stars) = rating_opt {
                    if let Some(cid) = shell.rtc_talk.active_call_id.clone() {
                        if let Some(fence) = shell.capture_client_fence() {
                            cx.spawn(
                                async move |weak: WeakEntity<AppShell>, app: &mut AsyncApp| {
                                    if !fence.preflight_ui(&weak, app).await {
                                        return;
                                    }
                                    let _ = fence
                                        .client
                                        .rate_call_with_feedback_with_token(
                                            &fence.token,
                                            fence.client_epoch,
                                            &cid,
                                            stars,
                                            None,
                                        )
                                        .await;
                                },
                            )
                            .detach();
                        }
                    }
                }
                if pending_hangup && !should_close {
                    shell.stop_live_call_media_only();
                    if let Some(cid) = shell.rtc_talk.active_call_id.clone() {
                        let peer_id = shell.rtc_talk.active_call_peer_id;
                        if let Some(fence) = shell.capture_client_fence() {
                            cx.spawn(
                                async move |weak: WeakEntity<AppShell>, app: &mut AsyncApp| {
                                    if !fence.preflight_ui(&weak, app).await {
                                        return;
                                    }
                                    send_call_lifecycle_with_fallback(
                                        &fence, &cid, "hangup", peer_id,
                                    )
                                    .await;
                                },
                            )
                            .detach();
                        }
                    }
                }
                if should_close {
                    shell.hangup_active_call(cx);
                }
            },
        )
        .detach();
    }

    pub(crate) fn stop_live_call_media_only(&mut self) {
        self.rtc_talk.active_call_generation = self.rtc_talk.active_call_generation.wrapping_add(1);
        let _ = self.rtc_talk.call_mic_recorder.stop();
        self.rtc_talk.audio_player.stop();
        if let Some(tx) = self.rtc_talk.live_call_transport.take() {
            self.client.runtime().spawn(async move {
                let _ = tx.close_live().await;
            });
        }
        if let Some(tx) = self.rtc_talk.ai_peer_transport.take() {
            self.client.runtime().spawn(async move {
                let _ = tx.close_live().await;
            });
        }
    }

    fn spawn_call_duration_and_media_pumps(
        &mut self,
        call_gen: u64,
        transport: Option<Arc<WebRtcPeerTransport>>,
        cx: &mut Context<Self>,
    ) {
        // 1-second call duration ticker enabling post-call Rating on hangup.
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                let keep = weak
                    .update(app, |shell, cx| {
                        if shell.rtc_talk.active_call_generation != call_gen {
                            return false;
                        }
                        let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() else {
                            return false;
                        };
                        let still_active = ov.update(cx, |o, ocx| {
                            if o.should_close || o.show_rate_call {
                                return false;
                            }
                            o.tick_duration();
                            ocx.notify();
                            true
                        });
                        still_active
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();

        // 20ms mic-to-RTP capture pump consuming Worker A's VoiceRecorder::drain_live_pcm_i16().
        if let Some(tx) = transport {
            let _ = self.rtc_talk.call_mic_recorder.start();
            let rt = self.client.runtime().clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                loop {
                    app.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                    let pcm_opt = weak
                        .update(app, |shell, _| {
                            if shell.rtc_talk.active_call_generation != call_gen
                                || shell.rtc_talk.talk_mode_overlay.is_none()
                            {
                                return None;
                            }
                            let drained = shell.rtc_talk.call_mic_recorder.drain_live_pcm_i16();
                            if !drained.is_empty() {
                                let _ = shell.rtc_talk.webrtc_engine.push_audio_level_pcm(&drained);
                            }
                            Some(drained)
                        })
                        .ok()
                        .flatten();
                    let Some(pcm) = pcm_opt else {
                        break;
                    };
                    if !pcm.is_empty() {
                        let tx_c = Arc::clone(&tx);
                        let _ = rt
                            .spawn(async move {
                                for frame in pcm.chunks(960) {
                                    let _ = tx_c.send_audio_pcm(frame).await;
                                }
                            })
                            .await;
                    }
                }
            })
            .detach();
        }
    }

    fn wire_live_transport_callbacks(
        &self,
        call_gen: u64,
        call_id: String,
        peer_id: Option<u64>,
        transport: &Arc<WebRtcPeerTransport>,
        fence: ClientCallFence,
        cx: &mut Context<Self>,
    ) {
        let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<LiveTransportEvent>();

        let ice_tx = ev_tx.clone();
        transport.set_ice_candidate_callback(Arc::new(move |frame| {
            if let SignalingFrame::IceCandidate {
                candidate,
                sdp_mid,
                sdp_mline_index,
                ..
            } = frame
            {
                let _ = ice_tx.send(LiveTransportEvent::IceCandidate {
                    candidate,
                    sdp_mid,
                    sdp_mline_index,
                });
            }
        }));

        let st_tx = ev_tx.clone();
        transport.set_state_change_callback(Arc::new(move |st| {
            let _ = st_tx.send(LiveTransportEvent::StateChanged(st));
        }));

        let aud_tx = ev_tx.clone();
        transport.set_audio_frame_callback(Arc::new(move |samples, sample_rate, channels| {
            let _ = aud_tx.send(LiveTransportEvent::RemoteAudio {
                samples: samples.to_vec(),
                sample_rate,
                channels,
            });
        }));

        let vid_tx = ev_tx;
        transport.set_video_frame_callback(Arc::new(move |frame| {
            let _ = vid_tx.send(LiveTransportEvent::RemoteVideo(frame.clone()));
        }));

        let tx_for_pump = Arc::clone(transport);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut audio_accum: Vec<i16> = Vec::with_capacity(4800);
            let mut started_pumps = false;
            loop {
                let next_ev = fence
                    .client
                    .runtime()
                    .spawn(async move {
                        let ev = ev_rx.recv().await;
                        (ev, ev_rx)
                    })
                    .await;
                let Ok((Some(ev), rx_back)) = next_ev else {
                    break;
                };
                ev_rx = rx_back;
                match ev {
                    LiveTransportEvent::IceCandidate {
                        candidate,
                        sdp_mid,
                        sdp_mline_index,
                    } => {
                        if call_id.is_empty() {
                            continue;
                        }
                        if !fence.preflight_ui(&weak, app).await {
                            break;
                        }
                        let sig = CallSignalRequest {
                            call_id: call_id.clone(),
                            signal_type: "ice_candidate".into(),
                            sdp: None,
                            candidate: Some(candidate),
                            sdp_mid,
                            sdp_mline_index: sdp_mline_index.map(u32::from),
                            reason: None,
                        };
                        let _ = fence
                            .client
                            .send_call_signal_with_token(
                                &fence.token,
                                fence.client_epoch,
                                sig,
                                peer_id,
                            )
                            .await;
                    }
                    LiveTransportEvent::StateChanged(state) => {
                        let tx_clone = Arc::clone(&tx_for_pump);
                        let keep = weak
                            .update(app, |shell, cx| {
                                if shell.rtc_talk.active_call_generation != call_gen {
                                    return false;
                                }
                                if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                                    ov.update(cx, |o, ocx| {
                                        match state {
                                            PeerConnectionState::Connected => {
                                                o.is_connected = true;
                                                o.set_signal_bars(4);
                                                o.set_state(if o.is_mic_muted {
                                                    TalkModeState::Muted
                                                } else {
                                                    TalkModeState::Listening
                                                });
                                            }
                                            PeerConnectionState::Connecting => {
                                                o.set_signal_bars(2);
                                                o.set_state(TalkModeState::Connecting);
                                            }
                                            PeerConnectionState::Disconnected => {
                                                o.set_signal_bars(1);
                                            }
                                            PeerConnectionState::Failed
                                            | PeerConnectionState::Closed => {
                                                o.is_connected = false;
                                                o.set_signal_bars(0);
                                            }
                                            PeerConnectionState::New => {}
                                        }
                                        ocx.notify();
                                    });
                                }
                                if state == PeerConnectionState::Connected && !started_pumps {
                                    started_pumps = true;
                                    shell.spawn_call_duration_and_media_pumps(
                                        call_gen,
                                        Some(tx_clone),
                                        cx,
                                    );
                                }
                                cx.notify();
                                state != PeerConnectionState::Closed
                            })
                            .unwrap_or(false);
                        if !keep {
                            break;
                        }
                    }
                    LiveTransportEvent::RemoteAudio {
                        samples,
                        sample_rate,
                        channels,
                    } => {
                        audio_accum.extend_from_slice(&samples);
                        let chunk_target = (sample_rate as usize / 10).max(960);
                        if audio_accum.len() >= chunk_target {
                            let to_play = std::mem::take(&mut audio_accum);
                            let _ = weak.update(app, |shell, _| {
                                if shell.rtc_talk.active_call_generation == call_gen {
                                    let _ = shell.rtc_talk.audio_player.play_pcm_chunk_nonblocking(
                                        "rtc_remote_audio",
                                        &to_play,
                                        sample_rate,
                                        channels,
                                    );
                                }
                            });
                        }
                    }
                    LiveTransportEvent::RemoteVideo(frame) => {
                        let _ = weak.update(app, |shell, cx| {
                            if shell.rtc_talk.active_call_generation == call_gen {
                                if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                                    ov.update(cx, |o, ocx| {
                                        o.video_viewport.ingest_raw_remote_rgba(
                                            frame.width,
                                            frame.height,
                                            &frame.data,
                                        );
                                        ocx.notify();
                                    });
                                }
                            }
                        });
                    }
                }
            }
        })
        .detach();
    }

    pub fn start_webrtc_call(
        &mut self,
        peer_id: u64,
        peer_name: String,
        is_video: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_active_chat_bot(cx) {
            self.start_ai_talk_mode_session(is_video, cx);
            return;
        }
        let Some((my_id, fence)) = self.build_session_fence() else {
            return;
        };
        let lang = self.active_lang_id();
        let pal = self.theme_state.palette;
        self.stop_live_call_media_only();
        let call_gen = self.rtc_talk.active_call_generation;
        self.occlude_browser_for_overlay(cx);
        self.prepare_for_media_or_call_overlay_open(cx);
        self.clear_non_call_overlays();
        self.reset_talk_session_flags();
        self.rtc_talk.active_call_peer_id = Some(peer_id);
        self.rtc_talk.active_call_is_video = is_video;
        self.rtc_talk.active_call_is_incoming = false;
        self.rtc_talk.pending_remote_offer_sdp = None;
        self.rtc_talk.pending_remote_ice_candidates.clear();
        self.rtc_talk.active_group_call_chat_id = None;
        self.rtc_talk.active_group_call_room_id = None;
        self.main_menu_drawer.update(cx, |d, _| d.close());
        let overlay = cx.new(|_| {
            let mut o = CallOverlay::new_live(peer_name.clone(), None, None, pal, lang);
            o.refresh_audio_output_devices();
            o.is_camera_on = is_video;
            o.video_viewport.set_local_camera_active(is_video);
            o
        });
        self.bind_talk_overlay_observer(&overlay, cx);
        self.rtc_talk.talk_mode_overlay = Some(overlay);
        self.reconcile_chat_scoped_toasts(cx);
        cx.notify();

        let chat_opt = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        )
        .map(|id| id as i64);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let turn_json = fence
                .client
                .get_turn_credentials_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            let tokens = turn_json
                .as_ref()
                .map(parse_turn_tokens_from_json)
                .unwrap_or_default();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let invite_res = fence
                .client
                .call_invite_with_token(
                    &fence.token,
                    fence.client_epoch,
                    &CallInviteRequest {
                        callee_id: peer_id,
                        is_video,
                        chat_id: chat_opt,
                    },
                )
                .await;
            let Ok(rec) = invite_res else {
                let err = invite_res.unwrap_err();
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) || shell.rtc_talk.active_call_generation != call_gen {
                        return;
                    }
                    shell.rtc_talk.talk_mode_overlay = None;
                    shell.clear_ime_if_below_z5_unoccluded(cx);
                    shell.reset_nav_destination_if(
                        &[NavDestination::TalkMode, NavDestination::Calls],
                        cx,
                    );
                    let msg = format!(
                        "{}: {}",
                        tr_str(shell.active_lang_id(), "通话发起失败", "Call failed"),
                        err
                    );
                    if let Some(cid) = chat_opt.and_then(|v| u64::try_from(v).ok()) {
                        if shell.stage.read(cx).active_chat_id == Some(cid) {
                            shell.show_chat_toast(cid, msg, 3200, cx);
                        }
                    } else {
                        shell.show_non_chat_toast(msg, 3200, cx);
                    }
                    cx.notify();
                });
                return;
            };

            let cfg = PeerTransportConfig {
                mode: TransportMode::Live,
                ice_servers: tokens.clone(),
                enable_audio: true,
                enable_video: is_video,
                audio_sample_rate: 48_000,
                audio_channels: 1,
                ..Default::default()
            };
            let transport_res = fence
                .client
                .runtime()
                .spawn(async move { WebRtcPeerTransport::new(cfg).await.map(Arc::new) })
                .await
                .ok()
                .and_then(|r| r.ok());
            let Some(transport) = transport_res else {
                let _ = weak.update(app, |shell, cx| {
                    if fence.is_valid(shell) && shell.rtc_talk.active_call_generation == call_gen {
                        shell.hangup_active_call(cx);
                    }
                });
                return;
            };

            let call_id = rec.call_id.clone();
            let fence_cb = fence.clone();
            let transport_store = Arc::clone(&transport);
            let still_valid = weak
                .update(app, |shell, cx| {
                    if !fence.is_valid(shell) || shell.rtc_talk.active_call_generation != call_gen {
                        return false;
                    }
                    shell.rtc_talk.webrtc_engine = WebRtcCallEngine::new(tokens);
                    shell.rtc_talk.active_call_id = Some(call_id.clone());
                    shell.rtc_talk.live_call_transport = Some(Arc::clone(&transport_store));
                    shell.wire_live_transport_callbacks(
                        call_gen,
                        call_id.clone(),
                        Some(peer_id),
                        &transport_store,
                        fence_cb,
                        cx,
                    );
                    shell.sync_calls_history(cx);
                    let _ = my_id;
                    true
                })
                .unwrap_or(false);
            if !still_valid {
                let _ = fence
                    .client
                    .runtime()
                    .spawn(async move {
                        let _ = transport.close_live().await;
                    })
                    .await;
                return;
            }

            let transport_offer = Arc::clone(&transport);
            let offer_sdp = fence
                .client
                .runtime()
                .spawn(async move { transport_offer.create_offer_live().await.ok() })
                .await
                .ok()
                .flatten();
            if let Some(sdp) = offer_sdp {
                let _ = weak.update(app, |shell, _| {
                    if shell.rtc_talk.active_call_generation == call_gen {
                        shell.rtc_talk.webrtc_engine.local_sdp = Some(sdp.clone());
                    }
                });
                let _ = fence
                    .client
                    .send_call_signal_with_token(
                        &fence.token,
                        fence.client_epoch,
                        CallSignalRequest {
                            call_id,
                            signal_type: "offer".into(),
                            sdp: Some(sdp),
                            candidate: None,
                            sdp_mid: None,
                            sdp_mline_index: None,
                            reason: None,
                        },
                        Some(peer_id),
                    )
                    .await;
            }
        })
        .detach();
    }

    pub fn accept_incoming_webrtc_call(&mut self, cx: &mut Context<Self>) {
        let Some(call_id) = self.rtc_talk.active_call_id.clone() else {
            return;
        };
        let Some((_, fence)) = self.build_session_fence() else {
            return;
        };
        let is_video = self.rtc_talk.active_call_is_video;
        let peer_id = self.rtc_talk.active_call_peer_id;
        let call_gen = self.rtc_talk.active_call_generation;
        let buffered_offer = self.rtc_talk.pending_remote_offer_sdp.clone();
        let buffered_ice = std::mem::take(&mut self.rtc_talk.pending_remote_ice_candidates);

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            send_call_lifecycle_with_fallback(&fence, &call_id, "accept", peer_id).await;
            let turn_json = fence
                .client
                .get_turn_credentials_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            let tokens = turn_json
                .as_ref()
                .map(parse_turn_tokens_from_json)
                .unwrap_or_default();
            let cfg = PeerTransportConfig {
                mode: TransportMode::Live,
                ice_servers: tokens.clone(),
                enable_audio: true,
                enable_video: is_video,
                audio_sample_rate: 48_000,
                audio_channels: 1,
                ..Default::default()
            };
            let transport_res = fence
                .client
                .runtime()
                .spawn(async move { WebRtcPeerTransport::new(cfg).await.map(Arc::new) })
                .await
                .ok()
                .and_then(|r| r.ok());
            let Some(transport) = transport_res else {
                return;
            };

            let fence_cb = fence.clone();
            let tx_store = Arc::clone(&transport);
            let live_offer = weak
                .update(app, |shell, cx| {
                    if !fence.is_valid(shell) || shell.rtc_talk.active_call_generation != call_gen {
                        return None;
                    }
                    shell.rtc_talk.webrtc_engine = WebRtcCallEngine::new(tokens);
                    shell.rtc_talk.live_call_transport = Some(Arc::clone(&tx_store));
                    shell.wire_live_transport_callbacks(
                        call_gen,
                        call_id.clone(),
                        peer_id,
                        &tx_store,
                        fence_cb,
                        cx,
                    );
                    let offer = shell
                        .rtc_talk
                        .pending_remote_offer_sdp
                        .take()
                        .or(buffered_offer);
                    let mut all_ice = buffered_ice;
                    all_ice.extend(shell.rtc_talk.pending_remote_ice_candidates.drain(..));
                    Some((offer, all_ice))
                })
                .ok()
                .flatten();

            let Some((offer_opt, all_ice)) = live_offer else {
                let _ = fence
                    .client
                    .runtime()
                    .spawn(async move {
                        let _ = transport.close_live().await;
                    })
                    .await;
                return;
            };

            if let Some(offer_sdp) = offer_opt {
                let tx_ans = Arc::clone(&transport);
                let offer_c = offer_sdp.clone();
                let answer_opt = fence
                    .client
                    .runtime()
                    .spawn(async move {
                        tx_ans
                            .set_remote_description_live(&offer_c, true)
                            .await
                            .ok()?;
                        for (cand, mid, mline) in all_ice {
                            let _ = tx_ans.add_ice_candidate(&cand, mid, mline).await;
                        }
                        tx_ans.create_answer_live().await.ok()
                    })
                    .await
                    .ok()
                    .flatten();
                if let Some(answer_sdp) = answer_opt {
                    let fp = compute_sdp_pair_emoji_fingerprint(&answer_sdp, &offer_sdp);
                    let emoji_str = fp.as_emoji_string();
                    let _ = weak.update(app, |shell, cx| {
                        if shell.rtc_talk.active_call_generation == call_gen {
                            let _ = shell
                                .rtc_talk
                                .webrtc_engine
                                .record_remote_sdp_and_fingerprint(&answer_sdp, &offer_sdp);
                            if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                                ov.update(cx, |o, ocx| {
                                    o.e2ee_emojis = emoji_str.clone();
                                    ocx.notify();
                                });
                            }
                        }
                    });
                    let _ = fence
                        .client
                        .send_call_signal_with_token(
                            &fence.token,
                            fence.client_epoch,
                            CallSignalRequest {
                                call_id,
                                signal_type: "answer".into(),
                                sdp: Some(answer_sdp),
                                candidate: None,
                                sdp_mid: None,
                                sdp_mline_index: None,
                                reason: None,
                            },
                            peer_id,
                        )
                        .await;
                }
            } else {
                // Re-stash ICE candidates until remote Offer arrives.
                let _ = weak.update(app, |shell, _| {
                    if shell.rtc_talk.active_call_generation == call_gen {
                        shell.rtc_talk.pending_remote_ice_candidates.extend(all_ice);
                    }
                });
            }
        })
        .detach();
    }

    pub fn decline_incoming_webrtc_call(&mut self, cx: &mut Context<Self>) {
        self.stop_live_call_media_only();
        self.rtc_talk.pending_remote_offer_sdp = None;
        self.rtc_talk.pending_remote_ice_candidates.clear();
        let peer_id = self.rtc_talk.active_call_peer_id.take();
        if let Some(call_id) = self.rtc_talk.active_call_id.take() {
            if let Some(fence) = self.capture_client_fence() {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    send_call_lifecycle_with_fallback(&fence, &call_id, "decline", peer_id).await;
                    let _ = weak.update(app, |shell, cx| {
                        if fence.is_valid(shell) {
                            shell.sync_calls_history(cx);
                        }
                    });
                })
                .detach();
            }
        }
        self.rtc_talk.talk_mode_overlay = None;
        self.clear_ime_if_below_z5_unoccluded(cx);
        self.reset_nav_destination_if(&[NavDestination::TalkMode, NavDestination::Calls], cx);
        cx.notify();
    }

    pub fn handle_live_call_signal(
        &mut self,
        call_id: &str,
        sig: CallSignalRequest,
        cx: &mut Context<Self>,
    ) {
        let st = sig.signal_type.to_ascii_lowercase();
        let call_gen = self.rtc_talk.active_call_generation;
        match st.as_str() {
            "offer" => {
                let Some(sdp) = sig.sdp.filter(|s| !s.trim().is_empty()) else {
                    return;
                };
                self.rtc_talk.pending_remote_offer_sdp = Some(sdp.clone());
                if let (Some(tx), Some(fence)) = (
                    self.rtc_talk.live_call_transport.clone(),
                    self.capture_client_fence(),
                ) {
                    let buffered_ice =
                        std::mem::take(&mut self.rtc_talk.pending_remote_ice_candidates);
                    let peer_id = self.rtc_talk.active_call_peer_id;
                    let cid = call_id.to_string();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        let offer_c = sdp.clone();
                        let answer_opt = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                tx.set_remote_description_live(&offer_c, true).await.ok()?;
                                for (cand, mid, mline) in buffered_ice {
                                    let _ = tx.add_ice_candidate(&cand, mid, mline).await;
                                }
                                tx.create_answer_live().await.ok()
                            })
                            .await
                            .ok()
                            .flatten();
                        if let Some(answer_sdp) = answer_opt {
                            let fp = compute_sdp_pair_emoji_fingerprint(&answer_sdp, &sdp);
                            let emoji_str = fp.as_emoji_string();
                            let _ = weak.update(app, |shell, cx| {
                                if shell.rtc_talk.active_call_generation == call_gen {
                                    let _ = shell
                                        .rtc_talk
                                        .webrtc_engine
                                        .record_remote_sdp_and_fingerprint(&answer_sdp, &sdp);
                                    if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                                        ov.update(cx, |o, ocx| {
                                            o.e2ee_emojis = emoji_str.clone();
                                            ocx.notify();
                                        });
                                    }
                                }
                            });
                            let _ = fence
                                .client
                                .send_call_signal_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    CallSignalRequest {
                                        call_id: cid,
                                        signal_type: "answer".into(),
                                        sdp: Some(answer_sdp),
                                        candidate: None,
                                        sdp_mid: None,
                                        sdp_mline_index: None,
                                        reason: None,
                                    },
                                    peer_id,
                                )
                                .await;
                        }
                    })
                    .detach();
                }
            }
            "answer" => {
                let Some(sdp) = sig.sdp.filter(|s| !s.trim().is_empty()) else {
                    return;
                };
                if let (Some(tx), Some(fence)) = (
                    self.rtc_talk.live_call_transport.clone(),
                    self.capture_client_fence(),
                ) {
                    let buffered_ice =
                        std::mem::take(&mut self.rtc_talk.pending_remote_ice_candidates);
                    let local_sdp = tx
                        .local_sdp()
                        .or_else(|| self.rtc_talk.webrtc_engine.local_sdp.clone())
                        .unwrap_or_default();
                    let answer_c = sdp.clone();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        let applied = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                tx.set_remote_description_live(&answer_c, false)
                                    .await
                                    .is_ok()
                                    .then(|| async move {
                                        for (cand, mid, mline) in buffered_ice {
                                            let _ = tx.add_ice_candidate(&cand, mid, mline).await;
                                        }
                                    })
                            })
                            .await
                            .ok()
                            .flatten();
                        if let Some(flush_fut) = applied {
                            let _ = fence.client.runtime().spawn(flush_fut).await;
                            let fp = compute_sdp_pair_emoji_fingerprint(&local_sdp, &sdp);
                            let emoji_str = fp.as_emoji_string();
                            let _ = weak.update(app, |shell, cx| {
                                if shell.rtc_talk.active_call_generation == call_gen {
                                    let _ = shell
                                        .rtc_talk
                                        .webrtc_engine
                                        .record_remote_sdp_and_fingerprint(&local_sdp, &sdp);
                                    if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                                        ov.update(cx, |o, ocx| {
                                            o.e2ee_emojis = emoji_str.clone();
                                            ocx.notify();
                                        });
                                    }
                                }
                            });
                        }
                    })
                    .detach();
                }
            }
            "ice_candidate" | "ice" => {
                let Some(cand) = sig.candidate.filter(|c| !c.trim().is_empty()) else {
                    return;
                };
                let mid = sig.sdp_mid;
                let mline = sig.sdp_mline_index.and_then(|v| u16::try_from(v).ok());
                if let Some(tx) = self.rtc_talk.live_call_transport.clone() {
                    if tx.remote_sdp().is_some() {
                        self.client.runtime().spawn(async move {
                            let _ = tx.add_ice_candidate(&cand, mid, mline).await;
                        });
                        return;
                    }
                }
                self.rtc_talk
                    .pending_remote_ice_candidates
                    .push((cand, mid, mline));
            }
            _ => {}
        }
    }

    fn resolve_group_participant_name(&self, chat_id: u64, user_id: u64) -> String {
        if self.session_sync.user_id == Some(user_id) {
            if let Some(u) = self.session_sync.username.as_deref() {
                if !u.trim().is_empty() {
                    return u.to_string();
                }
            }
        }
        if let Some(members) = self.session_sync.chat_members_by_chat.get(&chat_id) {
            if let Some(m) = members.iter().find(|m| m.user_id == user_id) {
                let full = match (m.first_name.as_deref(), m.last_name.as_deref()) {
                    (Some(f), Some(l)) if !f.trim().is_empty() && !l.trim().is_empty() => {
                        format!("{} {}", f.trim(), l.trim())
                    }
                    (Some(f), _) if !f.trim().is_empty() => f.trim().to_string(),
                    _ => m.username.clone().unwrap_or_default(),
                };
                if !full.is_empty() {
                    return full;
                }
            }
        }
        if let Some(c) = self
            .session_sync
            .contacts_list
            .iter()
            .find(|c| c.user_id == user_id)
        {
            let name = c.first_name.trim();
            if !name.is_empty() {
                return name.to_string();
            }
            if let Some(u) = c.username.as_deref() {
                if !u.trim().is_empty() {
                    return u.to_string();
                }
            }
        }
        format!("User #{user_id}")
    }

    pub fn apply_group_call_state_update(
        &mut self,
        chat_id: u64,
        room_id: String,
        participants: Vec<GroupCallParticipantDto>,
        active_speakers: Vec<u64>,
        screen_sharer: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let self_uid = self.session_sync.user_id.unwrap_or(0);
        let prev = self.rtc_talk.group_calls_by_chat.get(&chat_id).cloned();
        let dto = GroupCallStateDto {
            chat_id: chat_id as i64,
            room_id: room_id.clone(),
            title: prev.as_ref().and_then(|p| p.title.clone()),
            active: !participants.is_empty(),
            creator_user_id: prev.as_ref().map(|p| p.creator_user_id).unwrap_or(self_uid),
            participants: participants.clone(),
            active_speakers: active_speakers.clone(),
            screen_sharer,
            sdp_answer: prev.and_then(|p| p.sdp_answer),
            started_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        self.rtc_talk.group_calls_by_chat.insert(chat_id, dto);

        if self.rtc_talk.active_group_call_chat_id != Some(chat_id) {
            return;
        }
        if !room_id.trim().is_empty() {
            self.rtc_talk.active_group_call_room_id = Some(room_id.clone());
        }

        let mut tiles = Vec::with_capacity(participants.len());
        self.rtc_talk.group_call_speak_queue = CallsGroupSpeakRequestsQueue::new();
        for p in &participants {
            let uid = p.user_id.0;
            let name = self.resolve_group_participant_name(chat_id, uid);
            let is_speaking = active_speakers.contains(&uid) && !p.muted;
            let is_screen = p.screen_sharing || screen_sharer == Some(uid);
            if p.hand_raised {
                self.rtc_talk.group_call_speak_queue.raise_hand(uid, &name);
            }
            if let Some(ctrl) = self.rtc_talk.group_call_controller.as_mut() {
                ctrl.handle_audio_level(uid, if is_speaking { 0.85 } else { 0.0 });
            }
            tiles.push(GroupCallParticipantTile {
                user_id: uid,
                initials: derive_initials(&name),
                display_name: name,
                avatar_color: peer_avatar_color(uid),
                is_self: uid == self_uid,
                muted: p.muted,
                hand_raised: p.hand_raised,
                screen_sharing: is_screen,
                video_enabled: p.video_enabled,
                is_speaking,
                audio_level: if is_speaking { 0.85 } else { 0.0 },
            });
        }
        if let Some(ov) = self.rtc_talk.talk_mode_overlay.clone() {
            ov.update(cx, |o, ocx| {
                o.sync_group_participants(room_id, tiles, self_uid);
                ocx.notify();
            });
        }
        cx.notify();
    }

    pub fn start_or_join_group_call(
        &mut self,
        chat_id: u64,
        title: String,
        is_video: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((my_id, fence)) = self.build_session_fence() else {
            return;
        };
        let lang = self.active_lang_id();
        let pal = self.theme_state.palette;
        self.stop_live_call_media_only();
        let call_gen = self.rtc_talk.active_call_generation;
        self.occlude_browser_for_overlay(cx);
        self.prepare_for_media_or_call_overlay_open(cx);
        self.clear_non_call_overlays();
        self.reset_talk_session_flags();
        self.rtc_talk.active_call_id = None;
        self.rtc_talk.active_call_peer_id = None;
        self.rtc_talk.active_call_is_video = is_video;
        self.rtc_talk.active_group_call_chat_id = Some(chat_id);
        self.rtc_talk.active_group_call_room_id = None;
        let can_manage = self
            .session_sync
            .chat_members_by_chat
            .get(&chat_id)
            .and_then(|ms| ms.iter().find(|m| m.user_id == my_id))
            .is_some_and(|m| {
                let r = m.role.to_ascii_lowercase();
                r == "owner" || r == "creator" || r == "admin" || m.admin_rights > 0
            });
        let mut ctrl = CallsGroupController::new(chat_id, my_id, &title, can_manage);
        ctrl.start_join(false, is_video);
        self.rtc_talk.group_call_controller = Some(ctrl);
        self.rtc_talk.group_call_speak_queue = CallsGroupSpeakRequestsQueue::new();
        self.main_menu_drawer.update(cx, |d, _| d.close());

        let overlay = cx.new(|_| {
            let mut o = CallOverlay::new_group_call(
                chat_id,
                format!("group_{chat_id}"),
                title.clone(),
                can_manage,
                pal,
                lang,
            );
            o.is_camera_on = is_video;
            o
        });
        self.bind_talk_overlay_observer(&overlay, cx);
        self.rtc_talk.talk_mode_overlay = Some(overlay);
        self.reconcile_chat_scoped_toasts(cx);
        cx.notify();

        let title_req = title.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let turn_json = fence
                .client
                .get_turn_credentials_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            let tokens = turn_json
                .as_ref()
                .map(parse_turn_tokens_from_json)
                .unwrap_or_default();
            let cfg = PeerTransportConfig {
                mode: TransportMode::Live,
                ice_servers: tokens,
                enable_audio: true,
                enable_video: is_video,
                audio_sample_rate: 48_000,
                audio_channels: 1,
                ..Default::default()
            };
            let transport_opt = fence
                .client
                .runtime()
                .spawn(async move { WebRtcPeerTransport::new(cfg).await.map(Arc::new).ok() })
                .await
                .ok()
                .flatten();
            let sdp_offer = if let Some(ref tx) = transport_opt {
                let tx_c = Arc::clone(tx);
                fence
                    .client
                    .runtime()
                    .spawn(async move { tx_c.create_offer_live().await.ok() })
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };

            let existing = fence
                .client
                .http_client
                .get_group_call(&fence.token, chat_id as i64)
                .await
                .ok()
                .flatten();
            let join_res = if existing.as_ref().is_some_and(|g| g.active) {
                fence
                    .client
                    .http_client
                    .join_group_call(
                        &fence.token,
                        &JoinGroupCallRequest {
                            chat_id: chat_id as i64,
                            muted: false,
                            video_enabled: is_video,
                            sdp_offer,
                        },
                    )
                    .await
            } else {
                let created = fence
                    .client
                    .http_client
                    .create_group_call(
                        &fence.token,
                        &CreateGroupCallRequest {
                            chat_id: chat_id as i64,
                            title: Some(title_req),
                            join_muted: false,
                        },
                    )
                    .await;
                match created {
                    Ok(state) => {
                        if sdp_offer.is_some() || is_video {
                            fence
                                .client
                                .http_client
                                .join_group_call(
                                    &fence.token,
                                    &JoinGroupCallRequest {
                                        chat_id: chat_id as i64,
                                        muted: false,
                                        video_enabled: is_video,
                                        sdp_offer,
                                    },
                                )
                                .await
                                .or(Ok(state))
                        } else {
                            Ok(state)
                        }
                    }
                    Err(e) => Err(e),
                }
            };

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) || shell.rtc_talk.active_call_generation != call_gen {
                    return;
                }
                match join_res {
                    Ok(dto) => {
                        if let Some(ref tx) = transport_opt {
                            if let Some(ref ans) = dto.sdp_answer {
                                if ans.contains("v=0") {
                                    let tx_c = Arc::clone(tx);
                                    let ans_c = ans.clone();
                                    shell.client.runtime().spawn(async move {
                                        let _ =
                                            tx_c.set_remote_description_live(&ans_c, false).await;
                                    });
                                }
                            }
                            shell.rtc_talk.live_call_transport = Some(Arc::clone(tx));
                        }
                        if let Some(ctrl) = shell.rtc_talk.group_call_controller.as_mut() {
                            ctrl.on_network_connected();
                        }
                        if dto.creator_user_id == my_id {
                            if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                                ov.update(cx, |o, _| o.can_manage_group_call = true);
                            }
                        }
                        shell.apply_group_call_state_update(
                            chat_id,
                            dto.room_id,
                            dto.participants,
                            dto.active_speakers,
                            dto.screen_sharer,
                            cx,
                        );
                        shell.spawn_call_duration_and_media_pumps(call_gen, transport_opt, cx);
                    }
                    Err(err) => {
                        shell.rtc_talk.active_group_call_chat_id = None;
                        shell.rtc_talk.talk_mode_overlay = None;
                        shell.clear_ime_if_below_z5_unoccluded(cx);
                        let msg = format!(
                            "{}: {}",
                            tr_str(
                                shell.active_lang_id(),
                                "群组通话加入失败",
                                "Group call failed"
                            ),
                            err
                        );
                        shell.show_chat_toast(chat_id, msg, 3200, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn dispatch_group_call_mute(
        &mut self,
        chat_id: u64,
        target_user_id: Option<u64>,
        muted: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((_, fence)) = self.build_session_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Ok(dto) = fence
                .client
                .http_client
                .mute_group_call_participant(
                    &fence.token,
                    &MuteGroupCallParticipantRequest {
                        chat_id: chat_id as i64,
                        target_user_id,
                        muted,
                    },
                )
                .await
            {
                let _ = weak.update(app, |shell, cx| {
                    if fence.is_valid(shell) {
                        shell.apply_group_call_state_update(
                            chat_id,
                            dto.room_id,
                            dto.participants,
                            dto.active_speakers,
                            dto.screen_sharer,
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
    }

    fn dispatch_group_call_raise_hand(
        &mut self,
        chat_id: u64,
        raised: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((_, fence)) = self.build_session_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Ok(dto) = fence
                .client
                .http_client
                .raise_hand_group_call(&fence.token, chat_id as i64, raised)
                .await
            {
                let _ = weak.update(app, |shell, cx| {
                    if fence.is_valid(shell) {
                        shell.apply_group_call_state_update(
                            chat_id,
                            dto.room_id,
                            dto.participants,
                            dto.active_speakers,
                            dto.screen_sharer,
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
    }

    fn dispatch_group_call_screen_share(
        &mut self,
        chat_id: u64,
        active: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((_, fence)) = self.build_session_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Ok(dto) = fence
                .client
                .http_client
                .screen_share_group_call(&fence.token, chat_id as i64, active)
                .await
            {
                let _ = weak.update(app, |shell, cx| {
                    if fence.is_valid(shell) {
                        shell.apply_group_call_state_update(
                            chat_id,
                            dto.room_id,
                            dto.participants,
                            dto.active_speakers,
                            dto.screen_sharer,
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
    }

    pub fn start_ai_talk_mode_session(&mut self, is_video: bool, cx: &mut Context<Self>) {
        let Some((_, fence)) = self.build_session_fence() else {
            return;
        };
        let lang = self.active_lang_id();
        let pal = self.theme_state.palette;
        let chat_opt = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let peer_name = chat_opt
            .and_then(|cid| {
                self.session_sync
                    .rich_chats_by_id
                    .get(&cid)
                    .map(|rc| {
                        rc.peer_display_name
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| rc.title.clone())
                    })
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                let title = self.stage.read(cx).chat_title.clone();
                if title.trim().is_empty() {
                    None
                } else {
                    Some(title)
                }
            })
            .unwrap_or_else(|| "Fabushi AI".to_string());
        let callee_id = chat_opt
            .and_then(|cid| {
                self.session_sync
                    .rich_chats_by_id
                    .get(&cid)
                    .and_then(|rc| rc.peer_user_id)
                    .or_else(|| self.session_sync.chat_peer_user_ids.get(&cid).copied())
            })
            .or(chat_opt)
            .unwrap_or(777000);

        self.stop_live_call_media_only();
        let call_gen = self.rtc_talk.active_call_generation;
        self.occlude_browser_for_overlay(cx);
        self.prepare_for_media_or_call_overlay_open(cx);
        self.clear_non_call_overlays();
        self.main_menu_drawer.update(cx, |d, _| d.close());
        self.rtc_talk.talk_coordinator = TalkCoordinator::new();
        self.rtc_talk.active_talk_session_is_ai = true;
        self.rtc_talk.active_talk_bot_chat_id = chat_opt;
        self.rtc_talk.active_talk_session_id = None;
        self.rtc_talk.active_group_call_chat_id = None;
        self.rtc_talk.active_group_call_room_id = None;

        let ai_tap = Arc::new(DefaultAiMediaTap::new(48_000, 1, 0.05));
        self.rtc_talk.ai_media_tap = Arc::clone(&ai_tap);
        let vad_fence = fence.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                ai_tap.wait_for_barge_in().await;
                let barge_ctx = weak
                    .update(app, |shell, cx| {
                        if shell.rtc_talk.active_call_generation != call_gen
                            || !shell.rtc_talk.active_talk_session_is_ai
                            || shell.rtc_talk.talk_coordinator.state == TalkSessionState::Closed
                        {
                            return None;
                        }
                        shell.rtc_talk.talk_coordinator.handle_barge_in();
                        shell.rtc_talk.audio_player.stop();
                        shell.rtc_talk.ai_media_tap.reset_barge_in();
                        if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                            ov.update(cx, |o, ocx| {
                                o.set_state(TalkModeState::Listening);
                                ocx.notify();
                            });
                        }
                        cx.notify();
                        Some((
                            shell.rtc_talk.active_talk_session_id.clone(),
                            shell.rtc_talk.active_call_id.clone(),
                        ))
                    })
                    .ok()
                    .flatten();
                let Some((sid_opt, cid_opt)) = barge_ctx else {
                    break;
                };
                if let Some(sid) = sid_opt {
                    let payload = json!({
                        "session_id": sid,
                        "call_id": cid_opt,
                    });
                    let _ = vad_fence
                        .client
                        .talk_barge_in_with_token(
                            &vad_fence.token,
                            vad_fence.client_epoch,
                            &payload,
                        )
                        .await;
                }
            }
        })
        .detach();

        let overlay = cx.new(|_| {
            let mut o = CallOverlay::new_live(peer_name.clone(), None, None, pal, lang);
            o.refresh_audio_output_devices();
            o.is_camera_on = is_video;
            o.video_viewport.set_local_camera_active(is_video);
            o.latency_ms = 42;
            o.set_state(TalkModeState::Thinking);
            o.add_transcript(
                "System",
                tr_str(
                    lang,
                    "正在建立 AI 全双工语音会话...",
                    "Connecting Fabushi AI Talk Mode...",
                ),
                false,
            );
            o
        });
        self.bind_talk_overlay_observer(&overlay, cx);
        self.rtc_talk.talk_mode_overlay = Some(overlay);
        self.reconcile_chat_scoped_toasts(cx);
        cx.notify();

        let tap_for_live = Arc::clone(&self.rtc_talk.ai_media_tap);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let turn_json = fence
                .client
                .get_turn_credentials_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            let tokens = turn_json
                .as_ref()
                .map(parse_turn_tokens_from_json)
                .unwrap_or_default();
            let live_cfg = PeerTransportConfig {
                mode: TransportMode::Live,
                ice_servers: tokens,
                enable_audio: true,
                enable_video: is_video,
                audio_sample_rate: 48_000,
                audio_channels: 1,
                ..Default::default()
            };
            let live_tx_opt = fence
                .client
                .runtime()
                .spawn(async move {
                    WebRtcPeerTransport::new(live_cfg).await.ok().map(|tx| {
                        tx.set_ai_media_tap(tap_for_live);
                        Arc::new(tx)
                    })
                })
                .await
                .ok()
                .flatten();

            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let invite_res = fence
                .client
                .hermes_call_invite_with_token(
                    &fence.token,
                    fence.client_epoch,
                    &HermesCallInviteRequest {
                        callee_id,
                        is_video,
                        chat_id: chat_opt.map(|id| id as i64),
                    },
                )
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) || shell.rtc_talk.active_call_generation != call_gen {
                    return;
                }
                match invite_res {
                    Ok(rec) => {
                        let sid = rec
                            .talk_session_id
                            .clone()
                            .unwrap_or_else(|| format!("talk_{}", rec.call_id));
                        shell.rtc_talk.active_call_id = Some(rec.call_id.clone());
                        shell.rtc_talk.active_talk_session_id = Some(sid.clone());
                        shell.rtc_talk.talk_coordinator.session_id = sid;
                        shell.rtc_talk.ai_peer_transport = live_tx_opt.clone();
                        let _ = shell
                            .rtc_talk
                            .talk_coordinator
                            .transition(TalkSessionState::Listening);
                        let bot_display = rec
                            .bot_name
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| peer_name.clone());
                        if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                            ov.update(cx, |o, _| {
                                o.is_connected = true;
                                o.set_signal_bars(4);
                                o.latency_ms = 38;
                                o.set_state(TalkModeState::Listening);
                                o.add_transcript(
                                    &bot_display,
                                    tr_str(
                                        shell.active_lang_id(),
                                        "AI 实时语音已连接，可说话或发送语音回合。",
                                        "AI Talk Mode live. Speak, push-to-talk, or send a voice turn.",
                                    ),
                                    false,
                                );
                            });
                        }
                        shell.spawn_call_duration_and_media_pumps(call_gen, live_tx_opt, cx);
                        shell.sync_calls_history(cx);
                    }
                    Err(err) => {
                        shell.rtc_talk.talk_mode_overlay = None;
                        shell.clear_ime_if_below_z5_unoccluded(cx);
                        shell.reset_talk_session_flags();
                        shell.reset_nav_destination_if(
                            &[NavDestination::TalkMode, NavDestination::Calls],
                            cx,
                        );
                        let msg = format!(
                            "{}: {}",
                            tr_str(shell.active_lang_id(), "AI 语音连接失败", "AI Talk failed"),
                            err
                        );
                        if let Some(cid) = chat_opt {
                            if shell.stage.read(cx).active_chat_id == Some(cid) {
                                shell.show_chat_toast(cid, msg, 3200, cx);
                            }
                        } else {
                            shell.show_non_chat_toast(msg, 3200, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn send_ai_talk_voice_turn(
        &mut self,
        transcript: String,
        barge_in: bool,
        cx: &mut Context<Self>,
    ) {
        self.send_ai_talk_audio_turn(transcript, None, None, None, barge_in, cx);
    }

    pub fn send_ai_talk_audio_turn(
        &mut self,
        transcript: String,
        audio_wav_b64: Option<String>,
        sample_rate: Option<u32>,
        duration_ms: Option<u64>,
        barge_in: bool,
        cx: &mut Context<Self>,
    ) {
        let clean = transcript.trim().to_string();
        if clean.is_empty() && audio_wav_b64.is_none() && !barge_in {
            return;
        }
        let Some((_, fence)) = self.build_session_fence() else {
            return;
        };
        let lang = self.active_lang_id();
        let call_gen = self.rtc_talk.active_call_generation;
        if barge_in || self.rtc_talk.talk_coordinator.state == TalkSessionState::Speaking {
            self.rtc_talk.talk_coordinator.handle_barge_in();
            self.rtc_talk.audio_player.stop();
        }
        self.rtc_talk.ai_media_tap.reset_barge_in();
        let _ = self
            .rtc_talk
            .talk_coordinator
            .transition(TalkSessionState::Thinking);
        if let Some(ov) = self.rtc_talk.talk_mode_overlay.clone() {
            ov.update(cx, |o, _| {
                o.set_state(TalkModeState::Thinking);
                if !clean.is_empty() {
                    o.add_transcript(tr_str(lang, "我", "You"), &clean, true);
                } else if let Some(dur) = duration_ms {
                    o.add_transcript(
                        tr_str(lang, "我", "You"),
                        &format!(
                            "{} ({:.1}s)",
                            tr_str(lang, "已发送实时语音", "Spoken audio turn"),
                            (dur as f64) / 1000.0
                        ),
                        true,
                    );
                }
            });
        }
        cx.notify();

        let bot_chat_id = self.rtc_talk.active_talk_bot_chat_id;
        let bot_id = bot_chat_id.and_then(|cid| {
            self.session_sync
                .rich_chats_by_id
                .get(&cid)
                .and_then(|rc| rc.peer_user_id)
                .or_else(|| self.session_sync.chat_peer_user_ids.get(&cid).copied())
                .or(Some(cid))
        });
        let session_id = self.rtc_talk.active_talk_session_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .hermes_talk_turn_with_token(
                    &fence.token,
                    fence.client_epoch,
                    &HermesTalkTurnRequest {
                        session_id,
                        chat_id: bot_chat_id.map(|id| id as i64),
                        bot_id,
                        transcript: clean,
                        voice_preset: Some("hermes-neural".to_string()),
                        barge_in: Some(barge_in),
                        audio_wav_b64,
                        audio_file_id: None,
                        sample_rate,
                        duration_ms,
                    },
                )
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) || shell.rtc_talk.active_call_generation != call_gen {
                    return;
                }
                match res {
                    Ok(resp) => {
                        shell.rtc_talk.active_talk_session_id = Some(resp.session_id.clone());
                        shell.rtc_talk.talk_coordinator.session_id = resp.session_id.clone();

                        // Decode real server RIFF/WAV TTS (or synthesize pure-Rust RIFF/WAV locally).
                        let wav_opt: Option<Vec<u8>> = resp
                            .tts_audio_wav_b64
                            .as_deref()
                            .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
                            .filter(|b| b.len() > 44)
                            .or_else(|| {
                                if resp.reply_text.trim().is_empty() {
                                    None
                                } else {
                                    gpui_telegram_agent::hermes::tools_web_media::synthesize_speech_wav(
                                        &resp.reply_text,
                                        16_000,
                                    )
                                    .ok()
                                    .map(|(w, _, _)| w)
                                }
                            });

                        let mut played_audio = false;
                        if let Some(wav_bytes) = wav_opt {
                            let _ = shell
                                .rtc_talk
                                .talk_coordinator
                                .transition(TalkSessionState::Speaking);
                            if let Ok(decoded) = decode_wav_pcm(&wav_bytes) {
                                let chunk_samples = (decoded.sample_rate as usize / 10).max(160);
                                for chunk in decoded.samples.chunks(chunk_samples) {
                                    let mut pcm_le = Vec::with_capacity(chunk.len() * 2);
                                    for &s in chunk {
                                        pcm_le.extend_from_slice(&s.to_le_bytes());
                                    }
                                    let _ = shell.rtc_talk.talk_coordinator.enqueue_audio(pcm_le);
                                }
                            }
                            let track_key = format!("talk_tts_{}", resp.session_id);
                            if shell
                                .rtc_talk
                                .audio_player
                                .play_wav_bytes(&track_key, &wav_bytes)
                                .is_ok()
                            {
                                played_audio = true;
                                cx.spawn(async move |weak_p: WeakEntity<Self>, app_p: &mut AsyncApp| {
                                    loop {
                                        app_p
                                            .background_executor()
                                            .timer(Duration::from_millis(120))
                                            .await;
                                        let still_playing = weak_p
                                            .update(app_p, |s, pcx| {
                                                if s.rtc_talk.active_call_generation != call_gen {
                                                    return false;
                                                }
                                                let st = s.rtc_talk.audio_player.poll_state();
                                                if st == PlayerState::Playing {
                                                    true
                                                } else {
                                                    s.rtc_talk.talk_coordinator.resume_listening();
                                                    if let Some(ov) =
                                                        s.rtc_talk.talk_mode_overlay.clone()
                                                    {
                                                        ov.update(pcx, |o, ocx| {
                                                            if o.state == TalkModeState::Speaking {
                                                                o.set_state(TalkModeState::Listening);
                                                                ocx.notify();
                                                            }
                                                        });
                                                    }
                                                    pcx.notify();
                                                    false
                                                }
                                            })
                                            .unwrap_or(false);
                                        if !still_playing {
                                            break;
                                        }
                                    }
                                })
                                .detach();
                            }
                        }

                        if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                            ov.update(cx, |o, _| {
                                if !resp.reply_text.trim().is_empty() {
                                    let peer = o.peer_name.clone();
                                    o.add_transcript(&peer, &resp.reply_text, false);
                                }
                                if played_audio && resp.state != "listening" {
                                    o.set_state(TalkModeState::Speaking);
                                } else {
                                    o.set_state(TalkModeState::Listening);
                                }
                            });
                        }
                        if !played_audio || resp.state == "listening" {
                            shell.rtc_talk.talk_coordinator.resume_listening();
                        }
                        if let Some(cid) = bot_chat_id {
                            if shell.stage.read(cx).active_chat_id == Some(cid) {
                                shell.load_historical_messages(cid, cx);
                            }
                        }
                    }
                    Err(err) => {
                        shell.rtc_talk.talk_coordinator.resume_listening();
                        if let Some(ov) = shell.rtc_talk.talk_mode_overlay.clone() {
                            ov.update(cx, |o, _| o.set_state(TalkModeState::Listening));
                        }
                        let msg = format!(
                            "{}: {}",
                            tr_str(shell.active_lang_id(), "语音回合失败", "Talk turn failed"),
                            err
                        );
                        if shell.rtc_talk.talk_mode_overlay.is_some() {
                            shell.show_non_chat_toast(msg, 2800, cx);
                        } else if let Some(cid) = bot_chat_id {
                            if shell.stage.read(cx).active_chat_id == Some(cid) {
                                shell.show_chat_toast(cid, msg, 2800, cx);
                            }
                        } else {
                            shell.show_non_chat_toast(msg, 2800, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn interrupt_ai_talk_barge_in(&mut self, cx: &mut Context<Self>) {
        self.rtc_talk.talk_coordinator.handle_barge_in();
        self.rtc_talk.audio_player.stop();
        let lang = self.active_lang_id();
        if let Some(ov) = self.rtc_talk.talk_mode_overlay.clone() {
            ov.update(cx, |o, _| {
                o.set_state(TalkModeState::Listening);
                o.add_transcript(
                    "System",
                    tr_str(
                        lang,
                        "已触发 <60ms 打断 (Barge-In)，恢复收听中",
                        "Barge-In triggered (<60ms), listening resumed",
                    ),
                    false,
                );
            });
        }
        let Some(fence) = self.capture_client_fence() else {
            cx.notify();
            return;
        };
        let session_id = self.rtc_talk.active_talk_session_id.clone();
        let call_id = self.rtc_talk.active_call_id.clone();
        let chat_id = self.rtc_talk.active_talk_bot_chat_id.map(|id| id as i64);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Some(sid) = session_id.clone() {
                let payload = json!({
                    "session_id": sid,
                    "call_id": call_id,
                });
                let _ = fence
                    .client
                    .talk_barge_in_with_token(&fence.token, fence.client_epoch, &payload)
                    .await;
            } else {
                let _ = fence
                    .client
                    .hermes_talk_turn_with_token(
                        &fence.token,
                        fence.client_epoch,
                        &HermesTalkTurnRequest {
                            session_id,
                            chat_id,
                            bot_id: None,
                            transcript: String::new(),
                            voice_preset: None,
                            barge_in: Some(true),
                            ..Default::default()
                        },
                    )
                    .await;
            }
        })
        .detach();
        cx.notify();
    }

    pub fn process_incoming_ai_audio_pcm(
        &mut self,
        pcm: &[i16],
        sample_rate: u32,
        channels: u16,
        cx: &mut Context<Self>,
    ) -> bool {
        self.rtc_talk
            .ai_media_tap
            .on_incoming_pcm_frame(pcm, sample_rate, channels);
        if self.rtc_talk.ai_media_tap.trigger_vad_barge_in() {
            self.rtc_talk.talk_coordinator.handle_barge_in();
            self.rtc_talk.audio_player.stop();
            self.rtc_talk.ai_media_tap.reset_barge_in();
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn hangup_active_call(&mut self, cx: &mut Context<Self>) {
        self.stop_live_call_media_only();
        self.rtc_talk.webrtc_engine.hangup_local("user_hangup");
        let _ = self.rtc_talk.webrtc_engine.drain_outbound_frames();
        self.rtc_talk.talk_coordinator.close();
        self.rtc_talk.ai_media_tap.reset_barge_in();
        self.rtc_talk.pending_remote_offer_sdp = None;
        self.rtc_talk.pending_remote_ice_candidates.clear();
        let peer_id = self.rtc_talk.active_call_peer_id.take();
        let group_cid = self.rtc_talk.active_group_call_chat_id.take();
        self.rtc_talk.active_group_call_room_id = None;
        self.rtc_talk.group_call_controller = None;
        self.rtc_talk.group_call_speak_queue = CallsGroupSpeakRequestsQueue::new();
        self.reset_talk_session_flags();

        if let Some(cid) = group_cid {
            if let Some(fence) = self.capture_client_fence() {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let _ = fence
                        .client
                        .http_client
                        .leave_group_call(&fence.token, cid as i64)
                        .await;
                })
                .detach();
            }
        }
        if let Some(call_id) = self.rtc_talk.active_call_id.take() {
            if let Some(fence) = self.capture_client_fence() {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    send_call_lifecycle_with_fallback(&fence, &call_id, "hangup", peer_id).await;
                    let _ = weak.update(app, |shell, cx| {
                        if fence.is_valid(shell) {
                            shell.sync_calls_history(cx);
                        }
                    });
                })
                .detach();
            }
        }
        self.rtc_talk.talk_mode_overlay = None;
        self.clear_ime_if_below_z5_unoccluded(cx);
        self.reset_nav_destination_if(&[NavDestination::TalkMode, NavDestination::Calls], cx);
        cx.notify();
    }

    /// Opens the NetEase UU Remote-style Remote Computers hub (supersedes the legacy Cloud Host lease stub).
    pub fn open_computer_workbench_live(&mut self, cx: &mut Context<Self>) {
        self.open_remote_computers_hub(cx);
    }

    fn start_voice_recording_ticker(&mut self, cx: &mut Context<Self>) {
        self.overlays.voice_recording_ticker_gen =
            self.overlays.voice_recording_ticker_gen.wrapping_add(1);
        let ticker_gen = self.overlays.voice_recording_ticker_gen;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(Duration::from_millis(60))
                    .await;
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if shell.overlays.voice_recording_ticker_gen != ticker_gen
                            || !shell.rtc_talk.voice_recorder.is_recording()
                        {
                            return false;
                        }
                        let elapsed_secs =
                            shell.rtc_talk.voice_recorder.elapsed_ms() as f32 / 1000.0;
                        let level_u16 = shell.rtc_talk.voice_recorder.current_level();
                        let level_norm = ((level_u16 as f32) / 14_000.0).clamp(0.0, 1.0);
                        shell.composer.update(cx, |c, ccx| {
                            if c.voice_gesture.is_recording() {
                                c.voice_gesture.sync_live_sample(elapsed_secs, level_norm);
                                ccx.notify();
                            }
                        });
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

    pub fn toggle_voice_recording(&mut self, start: bool, cx: &mut Context<Self>) {
        let allow_headless = is_headless_audio_test_env();
        if start {
            if self.rtc_talk.voice_recorder.is_recording() {
                return;
            }
            let in_ai_talk = self.rtc_talk.talk_mode_overlay.is_some()
                && self.rtc_talk.active_talk_session_is_ai;
            if !in_ai_talk {
                if let Some(chat_id) = resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                ) {
                    if self.block_if_e2ee_plaintext_unsupported(
                        chat_id,
                        "端到端加密聊天暂不支持发送未加密语音消息",
                        "Unencrypted voice messages are disabled in E2EE chats",
                        cx,
                    ) {
                        self.composer.update(cx, |c, ccx| {
                            c.voice_gesture.cancel();
                            c.voice_gesture.waveform_samples.clear();
                            c.voice_gesture.state = VoiceGestureState::Idle;
                            c.voice_press_started_at = None;
                            ccx.notify();
                        });
                        cx.notify();
                        return;
                    }
                }
            }
            #[cfg(target_os = "macos")]
            if !allow_headless {
                match macos_mic_tcc::current_status() {
                    macos_mic_tcc::MicAuthStatus::Denied
                    | macos_mic_tcc::MicAuthStatus::Restricted => {
                        self.composer.update(cx, |c, ccx| {
                            c.voice_gesture.state = VoiceGestureState::Idle;
                            c.voice_press_started_at = None;
                            ccx.notify();
                        });
                        let lang = self.active_lang_id();
                        self.show_toast(
                            tr_str(
                                lang,
                                "未获得麦克风权限，请在“系统设置 → 隐私与安全性 → 麦克风”中开启 Fabushi 后重试",
                                "Microphone permission denied. Enable Fabushi in System Settings -> Privacy & Security -> Microphone and retry.",
                            ),
                            4500,
                            cx,
                        );
                        macos_mic_tcc::open_settings();
                        cx.notify();
                        return;
                    }
                    macos_mic_tcc::MicAuthStatus::NotDetermined => {
                        self.composer.update(cx, |c, ccx| {
                            c.voice_gesture.state = VoiceGestureState::Idle;
                            c.voice_press_started_at = None;
                            ccx.notify();
                        });
                        let lang = self.active_lang_id();
                        self.show_toast(
                            tr_str(
                                lang,
                                "请在系统弹窗中允许 Fabushi 访问麦克风，授权后再次点击录音",
                                "Please allow microphone access in the system prompt, then click the mic button again to record.",
                            ),
                            4000,
                            cx,
                        );
                        let rx = macos_mic_tcc::request_access_async();
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            let granted = rx.await.unwrap_or(false);
                            let _ = weak.update(app, |shell, cx| {
                                let lang = shell.active_lang_id();
                                if granted {
                                    shell.show_toast(
                                        tr_str(
                                            lang,
                                            "麦克风权限已授权，请点击麦克风按钮开始录音",
                                            "Microphone permission granted. Click the mic button to start recording.",
                                        ),
                                        3000,
                                        cx,
                                    );
                                } else {
                                    shell.show_toast(
                                        tr_str(
                                            lang,
                                            "未授予麦克风权限，请在“系统设置 → 隐私与安全性 → 麦克风”中开启",
                                            "Microphone access was not granted. Enable it in System Settings -> Privacy & Security -> Microphone.",
                                        ),
                                        4500,
                                        cx,
                                    );
                                }
                            });
                        })
                        .detach();
                        cx.notify();
                        return;
                    }
                    macos_mic_tcc::MicAuthStatus::Authorized => {}
                }
            }
            if in_ai_talk {
                self.rtc_talk.talk_coordinator.handle_barge_in();
                self.rtc_talk.audio_player.stop();
                if let Some(ov) = self.rtc_talk.talk_mode_overlay.clone() {
                    ov.update(cx, |o, _| o.set_state(TalkModeState::Listening));
                }
            }
            if let Err(err) = self.rtc_talk.voice_recorder.start_capturing(allow_headless) {
                self.composer.update(cx, |c, ccx| {
                    c.voice_gesture.state = VoiceGestureState::Idle;
                    c.voice_press_started_at = None;
                    ccx.notify();
                });
                let msg = format!(
                    "{}: {}",
                    tr_str(self.active_lang_id(), "麦克风不可用", "Microphone error"),
                    err
                );
                self.show_toast(msg, 3500, cx);
                cx.notify();
                return;
            }
            self.start_voice_recording_ticker(cx);
            cx.notify();
            return;
        }
        self.overlays.voice_recording_ticker_gen =
            self.overlays.voice_recording_ticker_gen.wrapping_add(1);
        let Ok(note) = self.rtc_talk.voice_recorder.stop() else {
            return;
        };
        if self.rtc_talk.talk_mode_overlay.is_some() && self.rtc_talk.active_talk_session_is_ai {
            let composer_draft = self.composer.read(cx).text().trim().to_string();
            let transcript = if !composer_draft.is_empty() {
                self.composer.update(cx, |c, _| c.set_text(String::new()));
                composer_draft
            } else {
                String::new()
            };
            let wav_b64 = base64::engine::general_purpose::STANDARD.encode(&note.wav_bytes);
            if let (Some(sid), Some(fence)) = (
                self.rtc_talk.active_talk_session_id.clone(),
                self.capture_client_fence(),
            ) {
                let mut pcm_le = Vec::with_capacity(note.pcm_samples.len() * 2);
                for &s in &note.pcm_samples {
                    pcm_le.extend_from_slice(&s.to_le_bytes());
                }
                let pcm_b64 = base64::engine::general_purpose::STANDARD.encode(&pcm_le);
                let sr = note.sample_rate;
                let dur = note.duration_ms.max(1) as u64;
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let payload = json!({
                        "session_id": sid,
                        "audio_pcm_b64": pcm_b64,
                        "sample_rate": sr,
                        "duration_ms": dur,
                    });
                    let _ = fence
                        .client
                        .enqueue_talk_audio_with_token(&fence.token, fence.client_epoch, &payload)
                        .await;
                })
                .detach();
            }
            self.send_ai_talk_audio_turn(
                transcript,
                Some(wav_b64),
                Some(note.sample_rate),
                Some(note.duration_ms.max(1) as u64),
                true,
                cx,
            );
            return;
        }
        let lang = self.active_lang_id();
        if !allow_headless && (note.pcm_samples.is_empty() || note.duration_ms < 250) {
            self.show_toast(
                tr_str(
                    lang,
                    "录音时间太短，已取消发送",
                    "Recording too short; cancelled.",
                ),
                2400,
                cx,
            );
            return;
        }
        if !allow_headless && note.is_effectively_silent() {
            self.show_toast(
                tr_str(
                    lang,
                    "未检测到麦克风声音（静音），请检查系统麦克风权限与输入设备",
                    "No microphone audio captured (silence). Check system microphone permission and input device.",
                ),
                3800,
                cx,
            );
            return;
        }
        let Some(chat_id) = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        ) else {
            return;
        };
        if self.block_if_e2ee_plaintext_unsupported(
            chat_id,
            "端到端加密聊天暂不支持发送未加密语音消息",
            "Unencrypted voice messages are disabled in E2EE chats",
            cx,
        ) {
            return;
        }
        let Some((my_id, fence)) = self.build_session_fence() else {
            return;
        };
        let dur_secs = ((note.duration_ms + 500) / 1000).max(1) as u32;
        let client_nonce = self.client.next_client_nonce();
        let msg_id = client_nonce;
        self.session_sync
            .pending_outgoing_nonces
            .insert(client_nonce, chat_id);
        let active_topic_id = self.active_topic_id_for_chat(chat_id);
        let send_as_peer_id = self
            .session_sync
            .send_as_peers
            .chosen(chat_id)
            .or_else(|| self.composer.read(cx).selected_send_as_peer_id);
        let local_bot_target = if self.can_run_local_fabushi_turn(cx)
            || self.is_local_fabushi_bootstrap_pending(cx)
        {
            self.resolve_fabushi_bot_target(chat_id, cx)
        } else {
            None
        };
        let run_local_group = local_bot_target.is_none()
            && self.is_group_chat_by_id(chat_id, cx)
            && self.should_run_local_group_orchestration(chat_id, cx);
        let skip_server_bot_reply = self.should_skip_server_bot_reply(chat_id, cx)
            || local_bot_target.is_some()
            || run_local_group;
        let floating_tabs_ctx_for_server = if !skip_server_bot_reply {
            self.collect_chat_floating_tabs_context(chat_id, cx)
        } else {
            None
        };
        let local_stt_router = self.bot_browser.local_fabushi.as_ref().map(|host| {
            let uid_str = my_id.to_string();
            let user_router = host.core_engine().resolve_providers(Some(&uid_str));
            let core_router = host.core_engine().providers().clone();
            (user_router, core_router)
        });
        let stt_locale_hint = if lang.starts_with("zh") {
            "zh-CN".to_string()
        } else {
            "en-US".to_string()
        };
        let sender = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Me".into());
        let local_cache_dir = std::env::temp_dir().join("fabushi_media_cache");
        let _ = std::fs::create_dir_all(&local_cache_dir);
        let local_key = format!("voice_local_{msg_id}");
        let local_wav_path = local_cache_dir.join(format!("{local_key}.wav"));
        let local_saved = std::fs::write(&local_wav_path, &note.wav_bytes).is_ok();
        let wav_len = note.wav_bytes.len() as u64;
        if local_saved {
            crate::views::stage::rich_meta::register_local_media_path(
                &local_key,
                local_wav_path.clone(),
            );
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let now_ts =
            crate::views::app_shell::shell_truth::format_authoritative_timestamp(Some(now_ms));
        self.stage.update(cx, |st, scx| {
            st.message_meta.entry(msg_id).or_default().timestamp_unix = now_ms / 1000;
            st.add_message(MessageItemModel {
                id: msg_id,
                sender_id: my_id,
                avatar_initials: derive_initials(&sender),
                avatar_color: peer_avatar_color(my_id),
                sender_name: sender,
                direction: MessageDirection::Outgoing,
                timestamp: now_ts,
                delivery_status: DeliveryStatus::Sending,
                reply_to: None,
                reactions: Vec::new(),
                content: MessageContent::Voice {
                    file_id: local_saved.then_some(local_key),
                    duration_secs: dur_secs,
                    waveform_5bit: note.waveform_bars.clone(),
                    playback_position_secs: 0.0,
                    is_playing: false,
                    playback_speed: 1.0,
                    transcript: None,
                },
                bot_keyboard: None,
                is_pinned: false,
            });
            scx.notify();
        });
        let target_thread_id = {
            let st = self.stage.read(cx);
            if st.active_chat_id == Some(chat_id) && !st.draft_side_chat {
                st.active_thread_id.clone()
            } else {
                None
            }
        };
        if let Some(ref tid) = target_thread_id {
            if local_bot_target.is_none() {
                self.session_sync
                    .pending_side_chat_nonces
                    .insert(client_nonce, (chat_id, tid.clone()));
            }
            self.persist_side_chat_threads_for_chat(chat_id, cx);
            self.persist_side_chat_messages_for_thread(chat_id, tid, cx);
        }
        let wav = note.wav_bytes;
        let wave = note.waveform_5bit;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let upload_fence = fence.clone();
            let wav_for_stt = if !allow_headless {
                Some(wav.clone())
            } else {
                None
            };
            let wav_path_for_stt = local_wav_path.clone();
            let (uploaded, voice_transcript) = fence
                .client
                .runtime()
                .spawn(async move {
                    let upload_fut = async move {
                        upload_fence
                            .client
                            .upload_media_with_token(
                                &upload_fence.token,
                                upload_fence.client_epoch,
                                "voice.wav",
                                "audio/wav",
                                wav,
                            )
                            .await
                            .ok()
                    };
                    let stt_fut = async move {
                        let Some(audio_bytes) = wav_for_stt else {
                            return None;
                        };
                        let stt_inner = async move {
                            // 1. Try configured local provider/env STT (Whisper, Groq, Gemini/Vertex multimodal, local whisper CLI)
                            let (user_r, core_r) = match local_stt_router {
                                Some((u, c)) => (Some(u), Some(c)),
                                None => (None, None),
                            };
                            let http_client = user_r
                                .as_ref()
                                .map(|r| r.http_client())
                                .unwrap_or_else(reqwest::Client::new);
                            if let Ok(res) =
                                gpui_telegram_agent::hermes::tools_web_media::transcribe_audio_bytes_with_router(
                                    &http_client,
                                    user_r.as_ref(),
                                    &audio_bytes,
                                    "voice.wav",
                                    "audio/wav",
                                    "auto",
                                    "auto",
                                )
                                .await
                            {
                                return Some(res.text);
                            }
                            if let Some(ref core) = core_r {
                                if let Ok(res) =
                                    gpui_telegram_agent::hermes::tools_web_media::transcribe_audio_bytes_with_router(
                                        &http_client,
                                        Some(core),
                                        &audio_bytes,
                                        "voice.wav",
                                        "audio/wav",
                                        "auto",
                                        "auto",
                                    )
                                    .await
                                {
                                    return Some(res.text);
                                }
                            }
                            // 2. Fallback to native macOS Speech.framework SFSpeechRecognizer
                            if local_saved {
                                if let Some(t) = macos_speech_stt::transcribe_wav_file(
                                    &wav_path_for_stt,
                                    Some(&stt_locale_hint),
                                    8_000,
                                )
                                .await
                                {
                                    return Some(t);
                                }
                            }
                            None
                        };
                        tokio::time::timeout(Duration::from_secs(12), stt_inner)
                            .await
                            .ok()
                            .flatten()
                            .map(|t| t.trim().to_string())
                            .filter(|t| !t.is_empty())
                    };
                    tokio::join!(upload_fut, stt_fut)
                })
                .await
                .unwrap_or((None, None));
            let Some(up) = uploaded else {
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    shell.session_sync.pending_outgoing_nonces.remove(&client_nonce);
                    shell.session_sync.pending_side_chat_nonces.remove(&client_nonce);
                    shell.stage.update(cx, |st, scx| {
                        if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                            if let Some(m) = st.messages.iter_mut().find(|m| m.id == msg_id) {
                                m.delivery_status = DeliveryStatus::Failed;
                            }
                        }
                        if let Some(ref tid) = target_thread_id {
                            if let Some(hist) = st.thread_messages.get_mut(&(chat_id, tid.clone()))
                            {
                                if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                                    m.delivery_status = DeliveryStatus::Failed;
                                }
                            }
                        } else if let Some(hist) = st.chat_histories.get_mut(&chat_id) {
                            if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                                m.delivery_status = DeliveryStatus::Failed;
                            }
                        }
                        scx.notify();
                    });
                    if let Some(ref tid) = target_thread_id {
                        shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                    }
                    let lang = shell.active_lang_id();
                    shell.show_chat_toast(
                        chat_id,
                        tr_str(lang, "语音消息上传失败", "Voice message upload failed").to_string(),
                        3200,
                        cx,
                    );
                });
                return;
            };
            if local_saved {
                crate::views::stage::rich_meta::register_local_media_path(
                    &up.file_id,
                    local_wav_path.clone(),
                );
            }
            let uploaded_file_id = up.file_id.clone();
            let uploaded_size = up.size_bytes.max(wav_len);
            let transcript_for_stage = voice_transcript.clone();
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.stage.update(cx, |st, scx| {
                    if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                        if let Some(m) = st.messages.iter_mut().find(|m| m.id == msg_id) {
                            if let MessageContent::Voice {
                                ref mut file_id,
                                ref mut transcript,
                                ..
                            } = m.content
                            {
                                *file_id = Some(uploaded_file_id.clone());
                                if transcript_for_stage.is_some() {
                                    *transcript = transcript_for_stage.clone();
                                }
                                scx.notify();
                            }
                        }
                    }
                    let hist_opt = match target_thread_id.as_deref() {
                        Some(tid) => st.thread_messages.get_mut(&(chat_id, tid.to_string())),
                        None => st.chat_histories.get_mut(&chat_id),
                    };
                    if let Some(hist) = hist_opt {
                        if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                            if let MessageContent::Voice {
                                ref mut file_id,
                                ref mut transcript,
                                ..
                            } = m.content
                            {
                                *file_id = Some(uploaded_file_id.clone());
                                if transcript_for_stage.is_some() {
                                    *transcript = transcript_for_stage.clone();
                                }
                            }
                        }
                    }
                });
                if let Some(ref tid) = target_thread_id {
                    shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                }
            });
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let skip_server_for_local_side_chat =
                target_thread_id.is_some() && local_bot_target.is_some();
            let send_res = if skip_server_for_local_side_chat {
                Some(0u64)
            } else {
                let send_fence = fence.clone();
                let transcript_for_wire = voice_transcript.clone();
                fence
                    .client
                    .runtime()
                    .spawn(async move {
                        if send_fence
                            .client
                            .ensure_pinned_session(send_fence.client_epoch, &send_fence.token)
                            .is_err()
                        {
                            return None;
                        }
                        let wire_text = transcript_for_wire
                            .as_deref()
                            .map(|t| format!("[Voice message ({dur_secs}s)]\n{t}"))
                            .unwrap_or_else(|| "Voice message".into());
                        let req = RichSendMessageRequest {
                            chat_id: chat_id as i64,
                            text: Some(wire_text),
                            content: Some(ProtoMessageContent::Voice(VoiceItem {
                                file_id: up.file_id,
                                duration_seconds: dur_secs,
                                waveform: wave,
                                mime_type: "audio/wav".into(),
                                size_bytes: uploaded_size,
                                transcript: transcript_for_wire,
                            })),
                            entities: Vec::new(),
                            reply_to: None,
                            quote_text: None,
                            topic_id: active_topic_id,
                            client_nonce: Some(client_nonce),
                            forward_from_chat_id: None,
                            forward_from_msg_id: None,
                            silent: false,
                            scheduled_at_ms: None,
                            inline_keyboard: None,
                            send_as_peer_id,
                            skip_server_bot_reply,
                            floating_tabs_context: floating_tabs_ctx_for_server,
                            ..Default::default()
                        };
                        send_fence
                            .client
                            .send_message_durable_with_token(
                                &send_fence.token,
                                send_fence.client_epoch,
                                req,
                            )
                            .await
                            .ok()
                            .map(|resp| resp.message_id.max(0) as u64)
                    })
                    .await
                    .ok()
                    .flatten()
            };
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.session_sync.pending_outgoing_nonces.remove(&client_nonce);
                shell.session_sync.pending_side_chat_nonces.remove(&client_nonce);
                let Some(server_id) = send_res else {
                    shell.stage.update(cx, |st, scx| {
                        if st.is_viewing_thread(chat_id, target_thread_id.as_deref()) {
                            if let Some(m) = st.messages.iter_mut().find(|m| m.id == msg_id) {
                                m.delivery_status = DeliveryStatus::Failed;
                            }
                        }
                        if let Some(ref tid) = target_thread_id {
                            if let Some(hist) = st.thread_messages.get_mut(&(chat_id, tid.clone()))
                            {
                                if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                                    m.delivery_status = DeliveryStatus::Failed;
                                }
                            }
                        } else if let Some(hist) = st.chat_histories.get_mut(&chat_id) {
                            if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                                m.delivery_status = DeliveryStatus::Failed;
                            }
                        }
                        scx.notify();
                    });
                    if let Some(ref tid) = target_thread_id {
                        shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                    }
                    let lang = shell.active_lang_id();
                    shell.show_chat_toast(
                        chat_id,
                        tr_str(lang, "语音消息发送失败", "Failed to send voice message").to_string(),
                        3200,
                        cx,
                    );
                    return;
                };
                if skip_server_for_local_side_chat {
                    if let Some(ref tid) = target_thread_id {
                        shell.stage.update(cx, |st, scx| {
                            if st.is_viewing_thread(chat_id, Some(tid)) {
                                if let Some(m) = st.messages.iter_mut().find(|m| m.id == msg_id) {
                                    m.delivery_status = DeliveryStatus::Sent;
                                }
                            }
                            if let Some(hist) = st.thread_messages.get_mut(&(chat_id, tid.clone()))
                            {
                                if let Some(m) = hist.iter_mut().find(|m| m.id == msg_id) {
                                    m.delivery_status = DeliveryStatus::Sent;
                                }
                            }
                            scx.notify();
                        });
                        shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                    }
                } else if server_id > 0 {
                    shell
                        .session_sync
                        .resolved_outgoing_nonces
                        .insert(client_nonce, server_id);
                    shell.stage.update(cx, |st, scx| {
                        let mut remapped = false;
                        if let Some(ref tid) = target_thread_id {
                            st.side_chat_server_msg_owners
                                .insert((chat_id, server_id), tid.clone());
                        }
                        if st.is_viewing_thread(chat_id, target_thread_id.as_deref())
                            && reconcile_stage_message_list(
                                &mut st.messages,
                                msg_id,
                                server_id,
                                DeliveryStatus::Sent,
                            )
                        {
                            st.remap_message_id(msg_id, server_id);
                            st.row_height_cache.rebuild_prefix_sums(&st.messages);
                            remapped = true;
                        }
                        let hist_opt = match target_thread_id.as_deref() {
                            Some(tid) => st.thread_messages.get_mut(&(chat_id, tid.to_string())),
                            None => st.chat_histories.get_mut(&chat_id),
                        };
                        if let Some(hist) = hist_opt {
                            if reconcile_stage_message_list(
                                hist,
                                msg_id,
                                server_id,
                                DeliveryStatus::Sent,
                            ) && !remapped
                            {
                                st.remap_message_id(msg_id, server_id);
                            }
                        }
                        scx.notify();
                    });
                    if let Some(ref tid) = target_thread_id {
                        shell.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                    }
                }
                if target_thread_id.is_none() && shell.stage.read(cx).active_chat_id == Some(chat_id)
                {
                    shell.load_historical_messages(chat_id, cx);
                }
                if local_saved && (local_bot_target.is_some() || run_local_group) {
                    let is_zh = shell.active_lang_id().starts_with("zh");
                    let voice_att = super::shell_bot_browser::LocalTurnAttachment {
                        local_path: local_wav_path,
                        file_name: format!("voice_{}.wav", server_id.max(msg_id)),
                        mime_type: "audio/wav".to_string(),
                        size_bytes: uploaded_size,
                        kind: "voice",
                        file_id: Some(uploaded_file_id),
                        duration_secs: Some(dur_secs),
                        transcript: voice_transcript,
                    };
                    let bot_attachments = vec![voice_att];
                    let prompt = super::shell_bot_browser::default_attachment_prompt(
                        &bot_attachments,
                        is_zh,
                    );
                    if let Some(target) = local_bot_target {
                        shell.spawn_local_fabushi_turn_or_wait_bootstrap_in_thread(
                            chat_id,
                            target_thread_id,
                            target,
                            None,
                            prompt,
                            Vec::new(),
                            bot_attachments,
                            cx,
                        );
                    } else if run_local_group {
                        shell.dispatch_local_group_turn_with_attachments(
                            chat_id,
                            None,
                            None,
                            prompt,
                            Vec::new(),
                            bot_attachments,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }
}
