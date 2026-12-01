use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_webrtc::{sha256_digest, CallsEmojiFingerprint};
use serde::{Deserialize, Serialize};
use crate::components::video_viewport::VideoViewport;
use crate::i18n::tr_str;
use crate::theme::assets::{tg_icon, IconName};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TalkModeState {
    Connecting,
    Listening,
    Thinking,
    Speaking,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub speaker: String,
    pub text: String,
    pub is_user: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupCallParticipantTile {
    pub user_id: u64,
    pub display_name: String,
    pub initials: String,
    pub avatar_color: u32,
    pub is_self: bool,
    pub muted: bool,
    pub hand_raised: bool,
    pub screen_sharing: bool,
    pub video_enabled: bool,
    pub is_speaking: bool,
    pub audio_level: f32,
}

pub struct CallOverlay {
    pub peer_name: String,
    pub persona_name: String,
    pub state: TalkModeState,
    pub is_connected: bool,
    pub transcript: Vec<TranscriptEntry>,
    pub is_mic_muted: bool,
    pub latency_ms: u32,
    pub should_close: bool,
    pub e2ee_emojis: String,
    pub is_camera_on: bool,
    pub is_screen_sharing: bool,
    pub noise_suppression_on: bool,
    pub is_group_call_grid: bool,
    pub video_viewport: VideoViewport,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub avatar_path: Option<String>,
    pub duration_secs: u64,
    pub signal_bars: u8,
    pub is_speaker_on: bool,
    pub available_outputs: Vec<String>,
    pub selected_output_device: String,
    pub show_rate_call: bool,
    pub call_rating: u8,
    pub pending_hangup: bool,
    pub pending_rating_submit: Option<u8>,
    pub is_incoming_ringing: bool,
    pub incoming_is_video: bool,
    pub pending_accept: bool,
    pub pending_decline: bool,
    pub pending_mute_change: Option<bool>,
    pub pending_camera_change: Option<bool>,
    pub pending_screen_share_change: Option<bool>,
    pub pending_speaker_change: Option<bool>,
    pub pending_output_device_change: Option<String>,
    pub pending_raise_hand_change: Option<bool>,
    pub pending_mute_participant: Option<(u64, bool)>,
    pub is_hand_raised: bool,
    pub group_chat_id: Option<u64>,
    pub group_room_id: Option<String>,
    pub group_participants: Vec<GroupCallParticipantTile>,
    pub active_screen_sharer_name: Option<String>,
    pub can_manage_group_call: bool,
}

impl CallOverlay {
    pub fn new(peer_name: String) -> Self {
        let persona_name = if peer_name.trim().is_empty() {
            "Voice Call".to_string()
        } else {
            peer_name.clone()
        };
        let e2ee_emojis =
            CallsEmojiFingerprint::from_sha256(sha256_digest(peer_name.as_bytes()))
                .as_emoji_string();
        let default_pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        Self {
            peer_name: peer_name.clone(),
            persona_name,
            state: TalkModeState::Listening,
            is_connected: true,
            transcript: Vec::new(),
            is_mic_muted: false,
            latency_ms: 0,
            should_close: false,
            e2ee_emojis,
            is_camera_on: false,
            is_screen_sharing: false,
            noise_suppression_on: true,
            is_group_call_grid: false,
            video_viewport: VideoViewport::new(peer_name, default_pal),
            palette: default_pal,
            language_id: "en".to_string(),
            avatar_path: None,
            duration_secs: 0,
            signal_bars: 4,
            is_speaker_on: true,
            available_outputs: vec!["Default Output".into(), "Headphones".into(), "Speakers".into()],
            selected_output_device: "Default Output".into(),
            show_rate_call: false,
            call_rating: 0,
            pending_hangup: false,
            pending_rating_submit: None,
            is_incoming_ringing: false,
            incoming_is_video: false,
            pending_accept: false,
            pending_decline: false,
            pending_mute_change: None,
            pending_camera_change: None,
            pending_screen_share_change: None,
            pending_speaker_change: None,
            pending_output_device_change: None,
            pending_raise_hand_change: None,
            pending_mute_participant: None,
            is_hand_raised: false,
            group_chat_id: None,
            group_room_id: None,
            group_participants: Vec::new(),
            active_screen_sharer_name: None,
            can_manage_group_call: false,
        }
    }

    pub fn new_live(
        peer_name: String,
        avatar_path: Option<String>,
        e2ee_emojis: Option<String>,
        palette: TdesktopThemePalette,
        language_id: &str,
    ) -> Self {
        let mut s = Self::new(peer_name.clone());
        s.state = TalkModeState::Connecting;
        s.is_connected = false;
        s.signal_bars = 0;
        s.available_outputs.clear();
        s.avatar_path = avatar_path.clone();
        s.e2ee_emojis = e2ee_emojis
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty())
            .unwrap_or_default();
        s.palette = palette;
        s.video_viewport = VideoViewport::new(peer_name, palette);
        s.video_viewport.avatar_path = avatar_path;
        s.language_id = language_id.to_string();
        s
    }

    pub fn refresh_audio_output_devices(&mut self) {
        let (_inputs, mut outputs) =
            gpui_telegram_media::media::audio::recorder::enumerate_audio_devices();
        if outputs.is_empty() {
            outputs.push("Default Output".to_string());
        }
        if !outputs.contains(&self.selected_output_device) {
            self.selected_output_device = outputs[0].clone();
        }
        self.available_outputs = outputs;
    }

    pub fn new_incoming(
        peer_name: String,
        is_video: bool,
        avatar_path: Option<String>,
        palette: TdesktopThemePalette,
        language_id: &str,
    ) -> Self {
        let mut s = Self::new_live(peer_name, avatar_path, None, palette, language_id);
        s.is_incoming_ringing = true;
        s.incoming_is_video = is_video;
        s.is_camera_on = is_video;
        s.refresh_audio_output_devices();
        s
    }

    pub fn new_group_call(
        chat_id: u64,
        room_id: String,
        title: String,
        can_manage: bool,
        palette: TdesktopThemePalette,
        language_id: &str,
    ) -> Self {
        let mut s = Self::new_live(title, None, None, palette, language_id);
        s.is_group_call_grid = true;
        s.group_chat_id = Some(chat_id);
        s.group_room_id = Some(room_id);
        s.can_manage_group_call = can_manage;
        s.refresh_audio_output_devices();
        s
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
        self.video_viewport.palette = palette;
    }
    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.language_id = language_id.into();
    }
    pub fn set_signal_bars(&mut self, bars: u8) {
        self.signal_bars = bars.min(4);
    }
    pub fn set_latency(&mut self, ms: u32) {
        self.latency_ms = ms;
    }
    pub fn set_duration(&mut self, secs: u64) {
        self.duration_secs = secs;
    }
    pub fn tick_duration(&mut self) {
        if self.is_connected && !self.show_rate_call && !self.is_incoming_ringing {
            self.duration_secs = self.duration_secs.saturating_add(1);
        }
    }

    pub fn accept_incoming(&mut self) {
        self.pending_accept = true;
        self.is_incoming_ringing = false;
        self.state = TalkModeState::Connecting;
    }

    pub fn decline_incoming(&mut self) {
        self.pending_decline = true;
        self.is_incoming_ringing = false;
        self.should_close = true;
    }

    pub fn toggle_camera(&mut self) {
        self.is_camera_on = !self.is_camera_on;
        self.video_viewport.set_local_camera_active(self.is_camera_on);
        self.pending_camera_change = Some(self.is_camera_on);
    }

    pub fn toggle_screen_share(&mut self) {
        self.is_screen_sharing = !self.is_screen_sharing;
        self.video_viewport.set_screen_sharing(self.is_screen_sharing);
        self.pending_screen_share_change = Some(self.is_screen_sharing);
    }

    pub fn toggle_speaker(&mut self) {
        self.is_speaker_on = !self.is_speaker_on;
        self.pending_speaker_change = Some(self.is_speaker_on);
    }

    pub fn toggle_raise_hand(&mut self) {
        self.is_hand_raised = !self.is_hand_raised;
        self.pending_raise_hand_change = Some(self.is_hand_raised);
    }

    pub fn request_mute_participant(&mut self, user_id: u64, muted: bool) {
        self.pending_mute_participant = Some((user_id, muted));
    }

    pub fn sync_group_participants(
        &mut self,
        room_id: String,
        tiles: Vec<GroupCallParticipantTile>,
        self_user_id: u64,
    ) {
        if !room_id.trim().is_empty() {
            self.group_room_id = Some(room_id);
        }
        self.active_screen_sharer_name = tiles
            .iter()
            .find(|t| t.screen_sharing)
            .map(|t| t.display_name.clone());
        if let Some(me) = tiles.iter().find(|t| t.user_id == self_user_id || t.is_self) {
            self.is_mic_muted = me.muted;
            self.is_hand_raised = me.hand_raised;
            self.is_screen_sharing = me.screen_sharing;
            self.is_camera_on = me.video_enabled;
            self.state = if me.muted {
                TalkModeState::Muted
            } else if me.is_speaking {
                TalkModeState::Speaking
            } else {
                TalkModeState::Listening
            };
        }
        self.group_participants = tiles;
        self.is_connected = true;
        if self.signal_bars == 0 {
            self.signal_bars = 4;
        }
    }

    pub fn enter_rate_call(&mut self) {
        self.show_rate_call = true;
        self.is_connected = false;
    }

    pub fn take_rating_submission(&mut self) -> Option<u8> {
        self.pending_rating_submit.take()
    }

    pub fn cycle_audio_output(&mut self) {
        if self.available_outputs.is_empty() {
            self.refresh_audio_output_devices();
        }
        if let Some(idx) = self
            .available_outputs
            .iter()
            .position(|d| d == &self.selected_output_device)
        {
            self.selected_output_device =
                self.available_outputs[(idx + 1) % self.available_outputs.len()].clone();
            self.pending_output_device_change = Some(self.selected_output_device.clone());
        } else if let Some(first) = self.available_outputs.first() {
            self.selected_output_device = first.clone();
            self.pending_output_device_change = Some(first.clone());
        }
    }

    pub fn submit_rating(&mut self, stars: u8) {
        self.call_rating = stars.clamp(1, 5);
        self.pending_rating_submit = Some(self.call_rating);
        self.should_close = true;
    }

    pub fn hangup(&mut self) {
        self.pending_hangup = true;
        if self.is_group_call_grid {
            self.should_close = true;
        } else if self.duration_secs > 0 && !self.show_rate_call {
            self.enter_rate_call();
        } else {
            self.should_close = true;
        }
    }

    pub fn set_state(&mut self, state: TalkModeState) {
        self.state = state;
        self.is_mic_muted = state == TalkModeState::Muted;
    }

    pub fn toggle_mute(&mut self) {
        self.is_mic_muted = !self.is_mic_muted;
        self.state = if self.is_mic_muted {
            TalkModeState::Muted
        } else {
            TalkModeState::Listening
        };
        self.pending_mute_change = Some(self.is_mic_muted);
    }

    pub fn add_transcript(&mut self, speaker: &str, text: &str, is_user: bool) {
        self.transcript.push(TranscriptEntry {
            speaker: speaker.to_string(),
            text: text.to_string(),
            is_user,
        });
    }
}

impl Default for CallOverlay {
    fn default() -> Self {
        Self::new(String::new())
    }
}

impl Render for CallOverlay {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let lang = self.language_id.clone();
        let (state_color, state_label) = match self.state {
            TalkModeState::Connecting => (pal.text_secondary, tr_str(&lang, "正在连接...", "Connecting...")),
            TalkModeState::Listening => (pal.accent, tr_str(&lang, "正在通话", "Connected")),
            TalkModeState::Thinking => (0x9b51e0, tr_str(&lang, "正在处理...", "Processing...")),
            TalkModeState::Speaking => (pal.success, tr_str(&lang, "语音传输中", "Audio Active")),
            TalkModeState::Muted => (pal.danger, tr_str(&lang, "已静音", "Microphone Muted")),
        };
        let duration_text = if self.duration_secs > 0 {
            format!("{:02}:{:02}", self.duration_secs / 60, self.duration_secs % 60)
        } else {
            state_label.to_string()
        };
        let latency_suffix = if self.latency_ms > 0 {
            format!(" · {} ms", self.latency_ms)
        } else {
            String::new()
        };
        let initial = self.persona_name.chars().next().unwrap_or('T').to_uppercase().to_string();
        let (av_top, _) = pal.peer_avatar_gradient(self.peer_name.len() as i64);
        let transcript_slice: Vec<TranscriptEntry> =
            self.transcript.iter().rev().take(2).rev().cloned().collect();

        let btn = |icon: IconName, active: bool, danger: bool, p: &TdesktopThemePalette| {
            let bg = if danger { p.danger } else if active { p.accent } else { p.input_bg };
            let fg = if danger || active { p.active_button_fg } else { p.icon_active };
            div()
                .cursor_pointer()
                .size(px(44.0))
                .rounded_full()
                .bg(rgb(bg))
                .flex()
                .items_center()
                .justify_center()
                .child(tg_icon(icon, 18.0, fg))
        };

        if self.show_rate_call {
            return div()
                .w(px(380.0))
                .rounded(px(18.0))
                .bg(rgb(pal.modal_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .p(px(24.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(14.0))
                .child(tg_icon(IconName::PhoneCall, 28.0, pal.accent))
                .child(div().text_base().font_weight(FontWeight::BOLD).text_color(rgb(pal.text_primary)).child(tr_str(&lang, "通话质量评价", "Rate This Call")))
                .child(div().text_xs().text_color(rgb(pal.text_secondary)).child(format!("{} · {}", self.persona_name, duration_text)))
                .child(div().flex().flex_row().gap(px(8.0)).children((1_u8..=5).map(|star| {
                    let filled = star <= self.call_rating;
                    div()
                        .cursor_pointer()
                        .p(px(6.0))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| { this.call_rating = star; cx.notify(); }))
                        .child(tg_icon(IconName::PremiumStar, 26.0, if filled { pal.accent } else { pal.muted_badge_bg }))
                })))
                .child(div().flex().flex_row().gap(px(10.0)).w_full().pt(px(6.0))
                    .child(div().flex_1().py(px(8.0)).rounded(px(8.0)).bg(rgb(pal.input_bg)).flex().items_center().justify_center().text_xs().text_color(rgb(pal.text_secondary)).cursor_pointer().on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.should_close = true; cx.notify(); })).child(tr_str(&lang, "跳过", "Skip")))
                    .when(self.call_rating > 0, |el| el.child(div().flex_1().py(px(8.0)).rounded(px(8.0)).bg(rgb(pal.accent)).flex().items_center().justify_center().text_xs().font_weight(FontWeight::BOLD).text_color(rgb(pal.active_button_fg)).cursor_pointer().on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { let r = this.call_rating; this.submit_rating(r); cx.notify(); })).child(tr_str(&lang, "提交评价", "Submit")))))
                .into_any_element();
        }

        if self.is_incoming_ringing {
            let incoming_label = if self.incoming_is_video {
                tr_str(&lang, "视频通话来电...", "Incoming Video Call")
            } else {
                tr_str(&lang, "语音通话来电...", "Incoming Voice Call")
            };
            return div()
                .w(px(380.0))
                .h(px(460.0))
                .rounded(px(18.0))
                .bg(rgb(pal.wallpaper_top))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .p(px(24.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_between()
                .child(div().w_full().flex().justify_end().child(div().cursor_pointer().p(px(5.0)).rounded_full().bg(rgb(pal.input_bg)).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.decline_incoming(); cx.notify(); })).child(tg_icon(IconName::Close, 13.0, pal.icon_fg))))
                .child(div().flex().flex_col().items_center().gap(px(12.0))
                    .child(div().size(px(120.0)).rounded_full().bg(TdesktopThemePalette::rgba_with_alpha(pal.success, 0.22)).flex().items_center().justify_center().child(if let Some(ref path) = self.avatar_path {
                        div().size(px(94.0)).rounded_full().overflow_hidden().child(img(path.clone()).size_full().object_fit(ObjectFit::Cover)).into_any_element()
                    } else {
                        div().size(px(94.0)).rounded_full().bg(rgb(av_top)).flex().items_center().justify_center().text_size(px(32.0)).font_weight(FontWeight::BOLD).text_color(rgb(pal.active_button_fg)).child(initial).into_any_element()
                    }))
                    .child(div().text_lg().font_weight(FontWeight::BOLD).text_color(rgb(pal.text_primary)).child(self.persona_name.clone()))
                    .child(div().text_xs().text_color(rgb(pal.success)).child(incoming_label)))
                .child(div().flex().flex_row().items_center().justify_center().gap(px(28.0))
                    .child(div().flex().flex_col().items_center().gap(px(6.0))
                        .child(div().cursor_pointer().size(px(54.0)).rounded_full().bg(rgb(pal.danger)).flex().items_center().justify_center().on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.decline_incoming(); cx.notify(); })).child(tg_icon(IconName::Hangup, 22.0, pal.active_button_fg)))
                        .child(div().text_xs().text_color(rgb(pal.text_secondary)).child(tr_str(&lang, "拒绝", "Decline"))))
                    .child(div().flex().flex_col().items_center().gap(px(6.0))
                        .child(div().cursor_pointer().size(px(54.0)).rounded_full().bg(rgb(pal.success)).flex().items_center().justify_center().on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.accept_incoming(); cx.notify(); })).child(tg_icon(if self.incoming_is_video { IconName::VideoCall } else { IconName::PhoneCall }, 22.0, pal.active_button_fg)))
                        .child(div().text_xs().text_color(rgb(pal.text_secondary)).child(tr_str(&lang, "接听", "Accept")))))
                .into_any_element();
        }

        if self.is_group_call_grid {
            let count = self.group_participants.len();
            let raised_count = self.group_participants.iter().filter(|t| t.hand_raised).count();
            let can_manage = self.can_manage_group_call;
            let tiles = self.group_participants.clone();
            let screen_sharer = self.active_screen_sharer_name.clone();
            return div()
                .w(px(560.0))
                .h(px(580.0))
                .rounded(px(18.0))
                .bg(rgb(pal.wallpaper_top))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .p(px(18.0))
                .flex()
                .flex_col()
                .justify_between()
                .gap(px(12.0))
                .child(div().flex().items_center().justify_between()
                    .child(div().flex().flex_col().gap(px(2.0))
                        .child(div().text_base().font_weight(FontWeight::BOLD).text_color(rgb(pal.text_primary)).child(self.persona_name.clone()))
                        .child(div().text_xs().text_color(rgb(pal.text_secondary)).child(format!("{} {} · {}", count, tr_str(&lang, "位参与者", "participants"), duration_text))))
                    .child(div().flex().flex_row().items_center().gap(px(8.0))
                        .when(raised_count > 0, |el| el.child(div().px(px(8.0)).py(px(3.0)).rounded_full().bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.22)).text_xs().text_color(rgb(pal.accent)).child(format!("✋ {raised_count}"))))
                        .child(div().cursor_pointer().p(px(5.0)).rounded_full().bg(rgb(pal.input_bg)).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.hangup(); cx.notify(); })).child(tg_icon(IconName::Close, 13.0, pal.icon_fg)))))
                .when_some(screen_sharer, |el, sharer| {
                    el.child(div().w_full().px(px(12.0)).py(px(8.0)).rounded(px(10.0)).bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)).border_1().border_color(rgb(pal.accent)).flex().items_center().justify_between()
                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(pal.text_primary)).child(format!("{} {}", sharer, tr_str(&lang, "正在共享屏幕", "is sharing screen"))))
                        .child(tg_icon(IconName::ScreenShare, 14.0, pal.accent)))
                })
                .child(div().flex_1().id("group-call-grid-scroll").overflow_y_scroll().flex().flex_row().flex_wrap().gap(px(10.0)).content_start().children(tiles.into_iter().map(|tile| {
                    let uid = tile.user_id;
                    let next_mute = !tile.muted;
                    let border_col = if tile.is_speaking { pal.success } else { pal.border_fg };
                    div()
                        .w(px(252.0))
                        .p(px(12.0))
                        .rounded(px(12.0))
                        .bg(rgb(pal.card_bg))
                        .border_2()
                        .border_color(rgb(border_col))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(div().flex().flex_row().items_center().gap(px(10.0))
                            .child(div().size(px(40.0)).rounded_full().bg(rgb(tile.avatar_color)).flex().items_center().justify_center().text_sm().font_weight(FontWeight::BOLD).text_color(rgb(pal.active_button_fg)).child(tile.initials))
                            .child(div().flex().flex_col().gap(px(2.0))
                                .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(pal.text_primary)).child(if tile.is_self { format!("{} ({})", tile.display_name, tr_str(&lang, "我", "You")) } else { tile.display_name }))
                                .child(div().text_xs().text_color(rgb(if tile.is_speaking { pal.success } else { pal.text_secondary })).child(if tile.hand_raised {
                                    tr_str(&lang, "✋ 举手发言", "✋ Hand Raised")
                                } else if tile.screen_sharing {
                                    tr_str(&lang, "共享屏幕中", "Sharing Screen")
                                } else if tile.muted {
                                    tr_str(&lang, "已静音", "Muted")
                                } else if tile.is_speaking {
                                    tr_str(&lang, "正在发言", "Speaking")
                                } else {
                                    tr_str(&lang, "已连接", "Listening")
                                }))))
                        .child(div().flex().flex_row().items_center().gap(px(6.0))
                            .when(tile.video_enabled, |el| el.child(tg_icon(IconName::VideoCall, 13.0, pal.accent)))
                            .when(can_manage && !tile.is_self, |el| {
                                el.child(div().cursor_pointer().p(px(4.0)).rounded_full().bg(rgb(pal.input_bg)).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    this.request_mute_participant(uid, next_mute);
                                    cx.notify();
                                })).child(tg_icon(if tile.muted { IconName::Mute } else { IconName::Mic }, 13.0, if tile.muted { pal.danger } else { pal.icon_active })))
                            })
                            .when(!(can_manage && !tile.is_self), |el| {
                                el.child(tg_icon(if tile.muted { IconName::Mute } else { IconName::Mic }, 13.0, if tile.muted { pal.danger } else { pal.success }))
                            }))
                })))
                .child(div().flex().items_center().justify_center().gap(px(12.0))
                    .child(div().cursor_pointer().px(px(12.0)).h(px(44.0)).rounded_full().bg(rgb(if self.is_hand_raised { pal.accent } else { pal.input_bg })).flex().items_center().justify_center().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(if self.is_hand_raised { pal.active_button_fg } else { pal.text_primary })).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.toggle_raise_hand(); cx.notify(); })).child(if self.is_hand_raised { tr_str(&lang, "✋ 放下", "✋ Lower") } else { tr_str(&lang, "✋ 举手", "✋ Raise") }))
                    .child(btn(IconName::VideoCall, self.is_camera_on, false, &pal).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.toggle_camera(); cx.notify(); })))
                    .child(btn(IconName::ScreenShare, self.is_screen_sharing, false, &pal).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.toggle_screen_share(); cx.notify(); })))
                    .child(btn(if self.is_mic_muted { IconName::Mute } else { IconName::Mic }, false, self.is_mic_muted, &pal).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.toggle_mute(); cx.notify(); })))
                    .child(btn(IconName::Speaker, self.is_speaker_on, false, &pal).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.toggle_speaker(); cx.notify(); })))
                    .child(btn(IconName::Hangup, false, true, &pal).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.hangup(); cx.notify(); }))))
                .into_any_element();
        }

        div()
            .w(px(380.0))
            .h(px(530.0))
            .rounded(px(18.0))
            .bg(rgb(pal.wallpaper_top))
            .border_1()
            .border_color(rgb(pal.border_fg))
            .p(px(20.0))
            .flex()
            .flex_col()
            .justify_between()
            .child(div().flex().items_center().justify_between()
                .child(div().flex().flex_row().items_center().gap(px(8.0))
                    .child(div().flex().flex_row().items_end().gap(px(2.0)).children((1_u8..=4).map(|b| div().w(px(3.0)).h(px((b as f32) * 3.0 + 2.0)).rounded(px(1.0)).bg(rgb(if b <= self.signal_bars { pal.success } else { pal.muted_badge_bg })))))
                    .child(div().text_xs().text_color(rgb(pal.text_secondary)).child(format!("{}{}", duration_text, latency_suffix))))
                .child(div().flex().flex_row().items_center().gap(px(8.0))
                    .when(!self.e2ee_emojis.is_empty(), |el| {
                        el.child(div().px(px(8.0)).py(px(3.0)).rounded_full().bg(TdesktopThemePalette::rgba_with_alpha(pal.card_bg, 0.72)).flex().flex_row().items_center().gap(px(4.0)).child(tg_icon(IconName::Lock, 11.0, pal.text_secondary)).child(div().text_xs().text_color(rgb(pal.text_primary)).child(self.e2ee_emojis.clone())))
                    })
                    .child(div().cursor_pointer().p(px(5.0)).rounded_full().bg(rgb(pal.input_bg)).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.should_close = true; cx.notify(); })).child(tg_icon(IconName::Close, 13.0, pal.icon_fg)))))
            .child(if self.video_viewport.has_active_video() {
                div().w_full().h(px(260.0)).rounded(px(12.0)).overflow_hidden().child(self.video_viewport.render_viewport(340.0, 260.0)).into_any_element()
            } else {
                div().flex().flex_col().items_center().gap(px(10.0))
                    .child(div().size(px(124.0)).rounded_full().bg(TdesktopThemePalette::rgba_with_alpha(state_color, 0.20)).flex().items_center().justify_center().child(if let Some(ref path) = self.avatar_path {
                        div().size(px(96.0)).rounded_full().overflow_hidden().child(img(path.clone()).size_full().object_fit(ObjectFit::Cover)).into_any_element()
                    } else {
                        div().size(px(96.0)).rounded_full().bg(rgb(av_top)).flex().items_center().justify_center().text_size(px(32.0)).font_weight(FontWeight::BOLD).text_color(rgb(pal.active_button_fg)).child(initial).into_any_element()
                    }))
                    .child(div().text_lg().font_weight(FontWeight::BOLD).text_color(rgb(pal.text_primary)).child(self.persona_name.clone()))
                    .child(div().text_xs().text_color(rgb(state_color)).child(if self.is_camera_on { format!("{} · Video On", state_label) } else { state_label.to_string() }))
                    .child(div().px(px(10.0)).py(px(4.0)).rounded_full().bg(rgb(pal.card_bg)).border_1().border_color(rgb(pal.border_fg)).text_xs().text_color(rgb(pal.text_secondary)).cursor_pointer().on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.cycle_audio_output(); cx.notify(); })).child(self.selected_output_device.clone()))
                    .into_any_element()
            })
            .when(!transcript_slice.is_empty(), |el| el.child(div().p(px(10.0)).rounded(px(10.0)).bg(rgb(pal.card_bg)).border_1().border_color(rgb(pal.border_fg)).flex().flex_col().gap(px(6.0)).children(transcript_slice.into_iter().map(|t| {
                div().flex().flex_col().child(div().text_xs().font_weight(FontWeight::BOLD).text_color(rgb(if t.is_user { pal.accent } else { pal.success })).child(t.speaker)).child(div().text_xs().text_color(rgb(pal.text_primary)).child(t.text))
            }))))
            .child(div().flex().items_center().justify_center().gap(px(12.0))
                .child(btn(IconName::Speaker, self.is_speaker_on, false, &pal).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.toggle_speaker(); cx.notify(); })))
                .child(btn(IconName::VideoCall, self.is_camera_on, false, &pal).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.toggle_camera(); cx.notify(); })))
                .child(btn(IconName::ScreenShare, self.is_screen_sharing, false, &pal).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.toggle_screen_share(); cx.notify(); })))
                .child(btn(if self.is_mic_muted { IconName::Mute } else { IconName::Mic }, false, self.is_mic_muted, &pal).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.toggle_mute(); cx.notify(); })))
                .child(btn(IconName::Hangup, false, true, &pal).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| { this.hangup(); cx.notify(); }))))
            .into_any_element()
    }
}
