//! Fullscreen MediaViewer Overlay (`MediaViewer`, `MediaViewerItem`, `VideoPipState`).

use gpui::*;
use gpui_telegram_media::{AudioPlaybackEngine, MediaViewPipView, VideoFramePlayer};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::theme::TdesktopThemePalette;
use crate::views::stage::media_viewer_ui::{render_media_viewer_overlay, MediaViewerUiAction};
use crate::views::stage::rich_meta::lookup_local_media_path;

/// Converts packed RGBA8 video frame bytes into a BGRA8 [`gpui::RenderImage`].
pub fn rgba8_to_render_image(
    width: u32,
    height: u32,
    rgba8: &[u8],
) -> Option<Arc<gpui::RenderImage>> {
    if width == 0 || height == 0 {
        return None;
    }
    let mut img_buf = image::RgbaImage::from_raw(width, height, rgba8.to_vec())?;
    for px in img_buf.chunks_exact_mut(4) {
        px.swap(0, 2); // RGBA -> BGRA for GPUI
    }
    Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
        img_buf,
    )])))
}

#[derive(Debug, Clone)]
pub struct MediaViewerItem {
    pub id: u64,
    pub url: String,
    pub is_video: bool,
    pub caption: Option<String>,
    pub sender_name: String,
    pub date: String,
    pub duration_secs: Option<u32>,
}

/// Detached floating Video Picture-in-Picture state (`320x180`, backed by [`MediaViewPipView`]).
pub struct VideoPipState {
    pub item: MediaViewerItem,
    pub video_player: Option<VideoFramePlayer>,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub is_playing: bool,
    pub speed: f64,
    pub is_muted: bool,
    pub current_frame: Option<Arc<gpui::RenderImage>>,
    pub pip_geometry: MediaViewPipView,
    pub audio_player: AudioPlaybackEngine,
    pub tick_generation: u64,
    pub no_forwards: bool,
}

impl VideoPipState {
    pub fn tick_frame(&mut self, delta_ms: i64) {
        if let Some(vp) = self.video_player.as_mut() {
            if self.is_playing {
                vp.play();
                vp.set_speed(self.speed);
                if let Some(frame) = vp.tick_ms(delta_ms) {
                    self.current_frame = rgba8_to_render_image(frame.width, frame.height, &frame.rgba8);
                }
                self.position_ms = vp.position_ms();
                self.duration_ms = vp.duration_ms();
                self.is_playing = vp.is_playing();
                self.pip_geometry.is_playing = self.is_playing;
            }
        } else if self.is_playing && self.duration_ms > 0 {
            let step = ((delta_ms as f64) * self.speed).round() as i64;
            let next = self.position_ms.saturating_add(step.max(1));
            if next >= self.duration_ms {
                self.position_ms = self.duration_ms;
                self.is_playing = false;
                self.pip_geometry.is_playing = false;
            } else {
                self.position_ms = next;
            }
        }
    }

    pub fn toggle_play(&mut self) {
        self.is_playing = !self.is_playing;
        self.pip_geometry.is_playing = self.is_playing;
        if let Some(vp) = self.video_player.as_mut() {
            if self.is_playing {
                vp.play();
            } else {
                vp.pause();
            }
        }
        if self.is_playing {
            if !self.is_muted {
                let _ = self.audio_player.resume();
            }
        } else {
            let _ = self.audio_player.pause();
        }
    }

    pub fn toggle_mute(&mut self) {
        self.is_muted = !self.is_muted;
        self.pip_geometry.volume = if self.is_muted { 0.0 } else { 1.0 };
        self.audio_player.set_volume(if self.is_muted { 0.0 } else { 1.0 });
        if self.is_muted {
            let _ = self.audio_player.pause();
        } else if self.is_playing {
            let _ = self.audio_player.resume();
        }
    }
}

pub struct MediaViewer {
    pub items: Vec<MediaViewerItem>,
    pub current_index: usize,
    pub zoom_level: f32,
    pub is_playing: bool,
    pub is_open: bool,
    pub should_close: bool,
    pub rotation_deg: u32,
    pub open_editor_requested: bool,
    pub saved_notice: Option<String>,
    pub pan_offset: Point<Pixels>,
    pub drag_origin: Option<Point<Pixels>>,
    pub pending_download_url: Option<String>,
    pub pending_forward_item_id: Option<u64>,
    pub pending_copy_url: Option<String>,
    pub pending_pip_request: Option<VideoPipState>,
    pub video_player: Option<VideoFramePlayer>,
    pub current_video_frame: Option<Arc<gpui::RenderImage>>,
    pub video_position_ms: i64,
    pub video_duration_ms: i64,
    pub video_speed: f64,
    pub video_muted: bool,
    pub video_audio_player: AudioPlaybackEngine,
    video_tick_gen: u64,
    pub palette: TdesktopThemePalette,
    pub lang_id: String,
    pub no_forwards: bool,
    pub focus_handle: Option<FocusHandle>,
}

impl MediaViewer {
    /// Truthful single-item viewer: only displays the actual clicked media item.
    pub fn new(media_url: String, is_video: bool) -> Self {
        let item = MediaViewerItem {
            id: 1,
            url: media_url,
            is_video,
            caption: None,
            sender_name: String::new(),
            date: String::new(),
            duration_secs: if is_video { Some(0) } else { None },
        };
        Self::from_gallery(vec![item], 0)
    }

    /// Explicit 3-item gallery fixture for legacy MediaViewer navigation unit tests.
    pub fn new_demo() -> Self {
        let items = vec![
            MediaViewerItem {
                id: 1,
                url: "https://example.com/photo1.jpg".to_string(),
                is_video: false,
                caption: Some("Telegram Desktop GPUI Architecture Showcase".to_string()),
                sender_name: "Alice Smith".to_string(),
                date: "Today at 10:15".to_string(),
                duration_secs: None,
            },
            MediaViewerItem {
                id: 2,
                url: "https://example.com/photo2.jpg".to_string(),
                is_video: false,
                caption: Some("Virtualized Message Stage Design".to_string()),
                sender_name: "Alice Smith".to_string(),
                date: "Today at 10:16".to_string(),
                duration_secs: None,
            },
            MediaViewerItem {
                id: 3,
                url: "https://example.com/clip.mp4".to_string(),
                is_video: true,
                caption: Some("Hardware Accelerated Canvas Scroll Recording".to_string()),
                sender_name: "Me".to_string(),
                date: "Today at 10:20".to_string(),
                duration_secs: Some(45),
            },
        ];
        Self::from_gallery(items, 0)
    }

    pub fn from_gallery(items: Vec<MediaViewerItem>, start_index: usize) -> Self {
        let idx = if items.is_empty() {
            0
        } else {
            start_index.min(items.len() - 1)
        };
        let init_dur_ms = items
            .get(idx)
            .and_then(|i| i.duration_secs)
            .map(|s| (s as i64) * 1000)
            .unwrap_or(0);
        let mut viewer = Self {
            items,
            current_index: idx,
            zoom_level: 1.0,
            is_playing: false,
            is_open: true,
            should_close: false,
            rotation_deg: 0,
            open_editor_requested: false,
            saved_notice: None,
            pan_offset: Point::default(),
            drag_origin: None,
            pending_download_url: None,
            pending_forward_item_id: None,
            pending_copy_url: None,
            pending_pip_request: None,
            video_player: None,
            current_video_frame: None,
            video_position_ms: 0,
            video_duration_ms: init_dur_ms,
            video_speed: 1.0,
            video_muted: false,
            video_audio_player: AudioPlaybackEngine::new(),
            video_tick_gen: 0,
            palette: TdesktopThemePalette::default(),
            lang_id: "en".to_string(),
            no_forwards: false,
            focus_handle: None,
        };
        viewer.try_load_current_local_video();
        viewer
    }

    pub fn with_no_forwards(mut self, no_forwards: bool) -> Self {
        self.no_forwards = no_forwards;
        self
    }

    pub fn set_no_forwards(&mut self, no_forwards: bool) {
        self.no_forwards = no_forwards;
    }

    pub fn can_save(&self) -> bool {
        !self.no_forwards
    }

    pub fn from_pip_state(mut pip: VideoPipState) -> Self {
        let mut viewer = Self::from_gallery(vec![pip.item.clone()], 0);
        viewer.video_position_ms = pip.position_ms;
        viewer.video_duration_ms = pip.duration_ms.max(viewer.video_duration_ms);
        viewer.video_speed = pip.speed;
        viewer.video_muted = pip.is_muted;
        viewer.is_playing = pip.is_playing;
        viewer.no_forwards = pip.no_forwards;
        viewer.current_video_frame = pip.current_frame.take();
        if let Some(mut vp) = pip.video_player.take() {
            vp.seek_ms(pip.position_ms);
            vp.set_speed(pip.speed);
            if pip.is_playing {
                vp.play();
            } else {
                vp.pause();
            }
            viewer.video_player = Some(vp);
        }
        pip.audio_player.stop();
        viewer
    }

    fn try_load_current_local_video(&mut self) {
        let Some(item) = self.items.get(self.current_index).cloned() else {
            return;
        };
        if !item.is_video {
            return;
        }
        if let Some(d) = item.duration_secs {
            if self.video_duration_ms == 0 {
                self.video_duration_ms = (d as i64) * 1000;
            }
        }
        let local = lookup_local_media_path(&item.url).or_else(|| {
            let p = Path::new(item.url.trim());
            p.is_file().then(|| p.to_path_buf())
        });
        if let Some(path) = local {
            let _ = self.load_video_file(&path);
        }
    }

    pub fn load_video_bytes(&mut self, bytes: &[u8]) -> bool {
        let Ok(player) = VideoFramePlayer::open_bytes(bytes, 960) else {
            return false;
        };
        self.install_video_player(player);
        true
    }

    pub fn load_video_file(&mut self, path: &Path) -> bool {
        let Ok(player) = VideoFramePlayer::open_file(path, 960) else {
            return false;
        };
        self.install_video_player(player);
        true
    }

    fn install_video_player(&mut self, mut player: VideoFramePlayer) {
        player.set_speed(self.video_speed);
        if self.video_position_ms > 0 {
            player.seek_ms(self.video_position_ms);
        }
        self.video_duration_ms = player.duration_ms().max(self.video_duration_ms);
        self.video_position_ms = player.position_ms();
        self.current_video_frame = player
            .current_frame()
            .and_then(|f| rgba8_to_render_image(f.width, f.height, &f.rgba8));
        if self.is_playing {
            player.play();
        }
        self.video_player = Some(player);
    }

    fn reset_video_playback_for_item_switch(&mut self) {
        self.video_tick_gen = self.video_tick_gen.wrapping_add(1);
        self.video_audio_player.stop();
        self.video_player = None;
        self.current_video_frame = None;
        self.video_position_ms = 0;
        self.video_duration_ms = self
            .current_item()
            .and_then(|i| i.duration_secs)
            .map(|s| (s as i64) * 1000)
            .unwrap_or(0);
        self.is_playing = false;
        self.try_load_current_local_video();
    }

    pub fn apply_theme(&mut self, palette: TdesktopThemePalette, lang_id: impl Into<String>) {
        self.palette = palette;
        self.lang_id = lang_id.into();
    }

    pub fn set_saved_notice(&mut self, notice: Option<String>) {
        self.saved_notice = notice;
    }

    pub fn next(&mut self) {
        if self.current_index + 1 < self.items.len() {
            self.current_index += 1;
            self.reset_zoom();
            self.reset_video_playback_for_item_switch();
        }
    }

    pub fn prev(&mut self) {
        if self.current_index > 0 {
            self.current_index -= 1;
            self.reset_zoom();
            self.reset_video_playback_for_item_switch();
        }
    }

    pub fn zoom_in(&mut self) {
        self.zoom_level = (self.zoom_level + 0.25).min(3.0);
    }

    pub fn zoom_out(&mut self) {
        self.zoom_level = (self.zoom_level - 0.25).max(0.5);
    }

    pub fn reset_zoom(&mut self) {
        self.zoom_level = 1.0;
        self.rotation_deg = 0;
        self.pan_offset = Point::default();
    }

    pub fn rotate_right(&mut self) {
        self.rotation_deg = (self.rotation_deg + 90) % 360;
    }

    pub fn toggle_play(&mut self) {
        self.is_playing = !self.is_playing;
        let item_id = self.current_item().map(|i| i.id).unwrap_or(0);
        if let Some(vp) = self.video_player.as_mut() {
            if self.is_playing {
                vp.set_speed(self.video_speed);
                vp.play();
                if !self.video_muted {
                    if let Some(wav) = vp.extracted_audio_wav() {
                        let key = format!("mv_audio_{item_id}");
                        self.video_audio_player.set_speed(self.video_speed);
                        self.video_audio_player.set_volume(1.0);
                        let _ = self.video_audio_player.play_wav_bytes(key, wav);
                        if self.video_position_ms > 0 {
                            let _ = self.video_audio_player.seek_ms(self.video_position_ms);
                        }
                    }
                }
            } else {
                vp.pause();
                let _ = self.video_audio_player.pause();
            }
        } else if !self.is_playing {
            let _ = self.video_audio_player.pause();
        }
    }

    pub fn seek_video_ratio(&mut self, ratio: f32) {
        let clamped = ratio.clamp(0.0, 1.0);
        let target_ms = ((self.video_duration_ms.max(0) as f64) * (clamped as f64)).round() as i64;
        self.video_position_ms = target_ms;
        if let Some(vp) = self.video_player.as_mut() {
            vp.seek_ms(target_ms);
            self.video_position_ms = vp.position_ms();
            self.current_video_frame = vp
                .current_frame()
                .and_then(|f| rgba8_to_render_image(f.width, f.height, &f.rgba8));
        }
        let _ = self.video_audio_player.seek_ms(self.video_position_ms);
    }

    pub fn cycle_video_speed(&mut self) {
        self.video_speed = if (self.video_speed - 1.0).abs() < 0.05 {
            1.5
        } else if (self.video_speed - 1.5).abs() < 0.05 {
            2.0
        } else {
            1.0
        };
        if let Some(vp) = self.video_player.as_mut() {
            vp.set_speed(self.video_speed);
        }
        let _ = self.video_audio_player.set_speed_live(self.video_speed);
    }

    pub fn toggle_video_mute(&mut self) {
        self.video_muted = !self.video_muted;
        if self.video_muted {
            self.video_audio_player.set_volume(0.0);
            let _ = self.video_audio_player.pause();
        } else {
            self.video_audio_player.set_volume(1.0);
            if self.is_playing {
                let _ = self.video_audio_player.resume();
            }
        }
    }

    pub fn tick_video_frame(&mut self, delta_ms: i64) {
        if !self.is_playing {
            return;
        }
        if let Some(vp) = self.video_player.as_mut() {
            if let Some(frame) = vp.tick_ms(delta_ms) {
                self.current_video_frame =
                    rgba8_to_render_image(frame.width, frame.height, &frame.rgba8);
            }
            self.video_position_ms = vp.position_ms();
            self.video_duration_ms = vp.duration_ms().max(self.video_duration_ms);
            self.is_playing = vp.is_playing();
            if !self.is_playing {
                self.video_audio_player.stop();
            }
        } else if self.video_duration_ms > 0 {
            let step = ((delta_ms as f64) * self.video_speed).round() as i64;
            let next = self.video_position_ms.saturating_add(step.max(1));
            if next >= self.video_duration_ms {
                self.video_position_ms = self.video_duration_ms;
                self.is_playing = false;
            } else {
                self.video_position_ms = next;
            }
        }
    }

    fn protected_notice_text(&self) -> String {
        if self.lang_id.starts_with("zh") {
            "受保护的聊天禁止保存、复制或转发媒体".to_string()
        } else {
            "Protected content cannot be saved, copied, or forwarded".to_string()
        }
    }

    pub fn request_save_download(&mut self) {
        if !self.can_save() {
            self.saved_notice = Some(self.protected_notice_text());
            return;
        }
        if let Some(url) = self.current_item().map(|i| i.url.clone()) {
            self.pending_download_url = Some(url);
        }
    }

    pub fn request_forward(&mut self) {
        if !self.can_save() {
            self.saved_notice = Some(self.protected_notice_text());
            return;
        }
        self.pending_forward_item_id = self.current_item().map(|i| i.id);
    }

    pub fn request_open_editor(&mut self) {
        if !self.can_save() {
            self.saved_notice = Some(self.protected_notice_text());
            return;
        }
        self.open_editor_requested = true;
    }

    pub fn request_copy_media(&mut self) {
        if !self.can_save() {
            self.saved_notice = Some(self.protected_notice_text());
            return;
        }
        self.pending_copy_url = self.current_item().map(|i| i.url.clone());
    }

    pub fn request_pip(&mut self) -> bool {
        let Some(item) = self.current_item().cloned() else {
            return false;
        };
        if !item.is_video {
            return false;
        }
        self.video_tick_gen = self.video_tick_gen.wrapping_add(1);
        self.video_audio_player.stop();
        let mut geom = MediaViewPipView::new();
        geom.open(320, 180);
        geom.x = 1280 - 320 - 16;
        geom.y = 800 - 180 - 16;
        geom.snap_to_screen(1280, 800);
        geom.is_playing = self.is_playing;
        geom.volume = if self.video_muted { 0.0 } else { 1.0 };

        let pip = VideoPipState {
            item,
            video_player: self.video_player.take(),
            position_ms: self.video_position_ms,
            duration_ms: self.video_duration_ms,
            is_playing: self.is_playing,
            speed: self.video_speed,
            is_muted: self.video_muted,
            current_frame: self.current_video_frame.clone(),
            pip_geometry: geom,
            audio_player: AudioPlaybackEngine::new(),
            tick_generation: 0,
            no_forwards: self.no_forwards,
        };
        self.pending_pip_request = Some(pip);
        self.should_close = true;
        true
    }

    pub fn current_item(&self) -> Option<&MediaViewerItem> {
        self.items.get(self.current_index)
    }

    fn start_video_frame_ticker(&mut self, cx: &mut Context<Self>) {
        self.video_tick_gen = self.video_tick_gen.wrapping_add(1);
        let tick_gen = self.video_tick_gen;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor().timer(Duration::from_millis(66)).await;
                let keep_going = weak
                    .update(app, |this, cx| {
                        if this.video_tick_gen != tick_gen || !this.is_playing || this.should_close
                        {
                            return false;
                        }
                        this.tick_video_frame(66);
                        cx.notify();
                        this.is_playing
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_action(&mut self, action: MediaViewerUiAction, cx: &mut Context<Self>) {
        match action {
            MediaViewerUiAction::Close => {
                self.video_audio_player.stop();
                self.should_close = true;
            }
            MediaViewerUiAction::Prev => self.prev(),
            MediaViewerUiAction::Next => self.next(),
            MediaViewerUiAction::SelectIndex(i) => {
                if i < self.items.len() {
                    self.current_index = i;
                    self.reset_zoom();
                    self.reset_video_playback_for_item_switch();
                }
            }
            MediaViewerUiAction::ZoomIn => self.zoom_in(),
            MediaViewerUiAction::ZoomOut => self.zoom_out(),
            MediaViewerUiAction::ResetZoom => self.reset_zoom(),
            MediaViewerUiAction::RotateRight => self.rotate_right(),
            MediaViewerUiAction::TogglePlay => {
                self.toggle_play();
                if self.is_playing {
                    self.start_video_frame_ticker(cx);
                }
            }
            MediaViewerUiAction::SeekVideo(frac) => self.seek_video_ratio(frac),
            MediaViewerUiAction::CycleVideoSpeed => self.cycle_video_speed(),
            MediaViewerUiAction::ToggleVideoMute => self.toggle_video_mute(),
            MediaViewerUiAction::CopyMedia => self.request_copy_media(),
            MediaViewerUiAction::EnterPip => {
                let _ = self.request_pip();
            }
            MediaViewerUiAction::SaveDownload => self.request_save_download(),
            MediaViewerUiAction::Forward => self.request_forward(),
            MediaViewerUiAction::OpenEditor => self.request_open_editor(),
            MediaViewerUiAction::PanStart(p) => self.drag_origin = Some(p),
            MediaViewerUiAction::PanMove(p) => {
                if let Some(orig) = self.drag_origin {
                    self.pan_offset = point(
                        self.pan_offset.x + (p.x - orig.x),
                        self.pan_offset.y + (p.y - orig.y),
                    );
                    self.drag_origin = Some(p);
                }
            }
            MediaViewerUiAction::PanEnd => self.drag_origin = None,
        }
        cx.notify();
    }
}

impl Default for MediaViewer {
    fn default() -> Self {
        Self::new(String::new(), false)
    }
}

impl Render for MediaViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_handle.is_none() {
            self.focus_handle = Some(cx.focus_handle());
        }
        let focus = self.focus_handle.clone().unwrap();

        div()
            .id("media-viewer-root")
            .track_focus(&focus)
            .key_context("MediaViewer")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        this.video_audio_player.stop();
                        this.should_close = true;
                    }
                    "left" => this.prev(),
                    "right" => this.next(),
                    "r" => this.rotate_right(),
                    "0" => this.reset_zoom(),
                    "=" | "+" => this.zoom_in(),
                    "-" => this.zoom_out(),
                    "space" => {
                        this.toggle_play();
                        if this.is_playing {
                            this.start_video_frame_ticker(cx);
                        }
                    }
                    _ => return,
                }
                cx.notify();
            }))
            .size_full()
            .child(render_media_viewer_overlay(
                &self.items,
                self.current_index,
                self.zoom_level,
                self.rotation_deg,
                self.pan_offset,
                self.is_playing,
                self.current_video_frame.as_ref(),
                self.video_position_ms,
                self.video_duration_ms,
                self.video_speed,
                self.video_muted,
                self.saved_notice.as_deref(),
                self.no_forwards,
                &self.palette,
                &self.lang_id,
                cx,
                |this, act, cx| this.handle_action(act, cx),
            ))
    }
}
