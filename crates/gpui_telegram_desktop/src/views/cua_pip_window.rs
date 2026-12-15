//! Borderless Always-on-Top System Picture-in-Picture (PiP) & Compact Dynamic-Notch Floating
//! Pill GPUI Window for Live CUA 2.0 Streams.
//!
//! Automatically surfaces whenever the Agent controls a local window, local desktop, Lume VM,
//! Docker Sandbox, or Remote Node (`WindowKind::PopUp`, non-activating, `hidesOnDeactivate=NO`
//! on macOS, `WS_EX_TOPMOST | WS_EX_NOACTIVATE` on Windows, `_NET_WM_STATE_ABOVE` on X11) so the
//! user always sees live activity over WeChat/Chrome/fullscreen Spaces and can switch between:
//! - **Expanded Live PiP**: locked aspect-ratio stream + 120Hz cursor overlay + key-combo/delivery
//!   chips + active step ticker + glowing AI control border + 1-click Pause / Take Over / Stop AI /
//!   Timeline / Open Chat / Compact Pill.
//! - **Compact Dynamic-Notch / Floating Pill**: sleek top-center pill showing pulsing AI dot +
//!   target app + live action/key-combo ticker + 1-click Expand / Take Over / Pause / Stop.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::AgentCursorPresenceDto;
use parking_lot::RwLock;

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::theme::{IconName, tg_icon};
use crate::views::computer_workbench::remote_viewer::cursors::{
    filter_cursors_for_cua_viewport, render_agent_cursors_overlay_layer,
};
use crate::views::computer_workbench::remote_viewer::geometry::{
    DisplayMappingSpec, NormalizedPointerCoords, ViewportFitMode, compute_rendered_image_rect,
    map_viewport_point_to_remote,
};
use crate::views::computer_workbench::remote_viewer::input_codec::{
    gpui_modifiers_to_vec, is_keyboard_release_chord, is_special_remote_key,
    keyboard_release_chord_hint, normalize_remote_key_name, pointer_button_str,
};
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

/// Default geometry for the expanded always-on-top CUA PiP floating window.
pub const CUA_PIP_DEFAULT_W: f32 = 360.0;
pub const CUA_PIP_DEFAULT_H: f32 = 248.0;
pub const CUA_PIP_MIN_W: f32 = 280.0;
pub const CUA_PIP_MIN_H: f32 = 40.0;
/// Geometry for the sleek Compact Dynamic-Notch / Floating Island Pill mode.
pub const CUA_NOTCH_PILL_W: f32 = 368.0;
pub const CUA_NOTCH_PILL_H: f32 = 40.0;
const CUA_PIP_SCREEN_MARGIN_PX: f32 = 24.0;

/// Presentation mode of the always-on-top floating CUA HUD window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CuaPipPresentationMode {
    /// Expanded live preview PiP window with 120Hz cursor & action controls.
    #[default]
    ExpandedPip,
    /// Sleek top-center Compact Dynamic-Notch / Floating Island Pill bar.
    CompactNotchPill,
}

impl CuaPipPresentationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExpandedPip => "expanded_pip",
            Self::CompactNotchPill => "compact_notch_pill",
        }
    }

    pub fn window_size(self) -> Size<Pixels> {
        match self {
            Self::ExpandedPip => size(px(CUA_PIP_DEFAULT_W), px(CUA_PIP_DEFAULT_H)),
            Self::CompactNotchPill => size(px(CUA_NOTCH_PILL_W), px(CUA_NOTCH_PILL_H)),
        }
    }
}

/// Active interaction mode inside the System PiP window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CuaPipDisplayMode {
    /// Passive live observation (pointer clicks do not hijack Agent input unless switched).
    #[default]
    Watch,
    /// Human takeover active: Agent lease paused, pointer/keyboard forwarded to target software.
    Interactive,
}

/// Honest connection/permission state shown when no live frame is rendered yet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CuaPipStatus {
    #[default]
    Connecting,
    Live,
    PermissionRequired(String),
    Unavailable(String),
    HumanCheckpoint {
        reason: String,
        message: String,
    },
    Closed(String),
}

/// Compact hover-to-pause confirmation prompt surfaced in PiP / Dynamic-Notch HUD.
#[derive(Debug, Clone, PartialEq)]
pub struct CuaPipConfirmPrompt {
    pub confirm_id: String,
    pub target_description: String,
    pub risk_reason: String,
    pub remaining_secs: u64,
    pub progress: f32,
    pub hovered: bool,
}

/// Thread-safe live state synchronized from `AppShell` into an open [`CuaPipWindowView`].
#[derive(Clone)]
pub struct CuaPipSharedState {
    pub window_id: String,
    pub bound_chat_id: u64,
    pub title: String,
    pub source_badge: String,
    pub source_color_hex: u32,
    pub mode: CuaPipDisplayMode,
    pub presentation: CuaPipPresentationMode,
    pub interaction_mode_label: String,
    pub interaction_mode_color_hex: u32,
    pub human_yielded_banner: Option<String>,
    pub active_draw_count: usize,
    pub pending_confirm: Option<CuaPipConfirmPrompt>,
    pub paused: bool,
    pub controller: String,
    pub status: CuaPipStatus,
    pub latest_frame: Option<Arc<gpui::RenderImage>>,
    pub frame_width: u32,
    pub frame_height: u32,
    pub logical_bounds: Option<[i32; 4]>,
    pub agent_cursors: Vec<AgentCursorPresenceDto>,
    pub active_step_label: Option<String>,
    pub key_combo_chip: Option<String>,
    pub delivery_chip: Option<String>,
    pub target_chip: Option<String>,
    pub last_frame_age_ms: u64,
    pub target_idle: bool,
    pub trajectory_steps_count: usize,
    pub fps_estimate: f32,
    pub can_focus_target_app: bool,
    pub is_zh: bool,
    pub palette: TdesktopThemePalette,
}

impl CuaPipSharedState {
    pub fn new(
        window_id: impl Into<String>,
        bound_chat_id: u64,
        title: impl Into<String>,
        source_badge: impl Into<String>,
        source_color_hex: u32,
        is_zh: bool,
        palette: TdesktopThemePalette,
    ) -> Self {
        Self {
            window_id: window_id.into(),
            bound_chat_id,
            title: title.into(),
            source_badge: source_badge.into(),
            source_color_hex,
            mode: CuaPipDisplayMode::Watch,
            presentation: CuaPipPresentationMode::ExpandedPip,
            interaction_mode_label: if is_zh {
                "后台".to_string()
            } else {
                "Background".to_string()
            },
            interaction_mode_color_hex: 0x3B82F6,
            human_yielded_banner: None,
            active_draw_count: 0,
            pending_confirm: None,
            paused: false,
            controller: "agent".to_string(),
            status: CuaPipStatus::Connecting,
            latest_frame: None,
            frame_width: 0,
            frame_height: 0,
            logical_bounds: None,
            agent_cursors: Vec::new(),
            active_step_label: None,
            key_combo_chip: None,
            delivery_chip: None,
            target_chip: None,
            last_frame_age_ms: 0,
            target_idle: false,
            trajectory_steps_count: 0,
            fps_estimate: 0.0,
            can_focus_target_app: false,
            is_zh,
            palette,
        }
    }

    pub fn display_mapping(&self) -> DisplayMappingSpec {
        let w = self.frame_width.max(640);
        let h = self.frame_height.max(360);
        let (lw, lh, ox, oy) = match self.logical_bounds {
            Some([bx, by, bw, bh]) if bw > 0 && bh > 0 => (bw as u32, bh as u32, bx, by),
            _ => (w, h, 0, 0),
        };
        DisplayMappingSpec::from_explicit(0, ox, oy, w, h, lw, lh, 100)
    }
}

/// Actions emitted from the detached always-on-top PiP / Notch HUD back to `AppShell`.
#[derive(Debug, Clone, PartialEq)]
pub enum CuaPipAction {
    OpenChat {
        chat_id: u64,
        window_id: String,
    },
    OpenTimeline {
        chat_id: u64,
        window_id: String,
    },
    FocusTargetApp {
        window_id: String,
    },
    SetPresentation {
        window_id: String,
        presentation: CuaPipPresentationMode,
    },
    TogglePause {
        window_id: String,
        paused: bool,
    },
    StopAgentTurn {
        chat_id: u64,
        window_id: String,
    },
    SetInteractive {
        window_id: String,
        interactive: bool,
    },
    HandBackToAgent {
        window_id: String,
    },
    ClearDrawings {
        window_id: String,
    },
    ResolveConfirm {
        window_id: String,
        approved: bool,
    },
    SetConfirmHovered {
        window_id: String,
        hovered: bool,
    },
    PointerEvent {
        window_id: String,
        action: String,
        button: Option<String>,
        click_count: u8,
        nx: f32,
        ny: f32,
        dx: Option<f32>,
        dy: Option<f32>,
        modifiers: Vec<String>,
    },
    KeyEvent {
        window_id: String,
        action: String,
        key: Option<String>,
        text: Option<String>,
        modifiers: Vec<String>,
    },
    Close {
        window_id: String,
    },
}

/// Builds platform [`WindowOptions`] for a borderless always-on-top CUA PiP / Dynamic-Notch HUD
/// window anchored cleanly at bottom-right (Expanded PiP) or top-center (Compact Notch Pill).
pub fn build_cua_pip_window_options_for_mode(
    cx: &App,
    mode: CuaPipPresentationMode,
) -> WindowOptions {
    let win_size = mode.window_size();
    let w_f32 = f32::from(win_size.width);
    let h_f32 = f32::from(win_size.height);
    let bounds = if let Some(display) = cx.primary_display() {
        let db = display.bounds();
        let ox = f32::from(db.origin.x);
        let oy = f32::from(db.origin.y);
        let dw = f32::from(db.size.width);
        let dh = f32::from(db.size.height);
        match mode {
            CuaPipPresentationMode::CompactNotchPill => {
                let x = (ox + (dw - w_f32) * 0.5).max(ox + 12.0);
                let y = oy + if cfg!(target_os = "macos") { 6.0 } else { 14.0 };
                Bounds::new(point(px(x), px(y)), win_size)
            }
            CuaPipPresentationMode::ExpandedPip => {
                let x = (ox + dw - w_f32 - CUA_PIP_SCREEN_MARGIN_PX)
                    .max(ox + CUA_PIP_SCREEN_MARGIN_PX);
                let y = (oy + dh - h_f32 - CUA_PIP_SCREEN_MARGIN_PX * 2.0)
                    .max(oy + CUA_PIP_SCREEN_MARGIN_PX);
                Bounds::new(point(px(x), px(y)), win_size)
            }
        }
    } else {
        Bounds::centered(None, win_size, cx)
    };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: mode == CuaPipPresentationMode::ExpandedPip,
        is_minimizable: false,
        display_id: None,
        window_background: WindowBackgroundAppearance::Opaque,
        app_id: Some("com.fabushi.cua-pip".to_string()),
        window_min_size: Some(size(px(CUA_PIP_MIN_W), px(CUA_PIP_MIN_H))),
        window_decorations: Some(WindowDecorations::Client),
        tabbing_identifier: None,
    }
}

/// Builds default platform [`WindowOptions`] for the expanded always-on-top CUA PiP window.
pub fn build_cua_pip_window_options(cx: &App) -> WindowOptions {
    build_cua_pip_window_options_for_mode(cx, CuaPipPresentationMode::ExpandedPip)
}

/// Opens a new always-on-top System PiP / Dynamic-Notch HUD GPUI window bound to `shared`.
pub fn open_cua_pip_window(
    shared: Arc<RwLock<CuaPipSharedState>>,
    action_tx: tokio::sync::mpsc::UnboundedSender<CuaPipAction>,
    cx: &mut App,
) -> Result<WindowHandle<CuaPipWindowView>, String> {
    let initial_mode = shared.read().presentation;
    let options = build_cua_pip_window_options_for_mode(cx, initial_mode);
    let close_tx = action_tx.clone();
    let close_wid = shared.read().window_id.clone();
    cx.open_window(options, move |window, cx| {
        window.on_window_should_close(cx, move |_win, _app| {
            let _ = close_tx.send(CuaPipAction::Close {
                window_id: close_wid.clone(),
            });
            true
        });
        cx.new(|cx| CuaPipWindowView::new(shared, action_tx, cx))
    })
    .map_err(|e| format!("Failed to open Fabushi CUA PiP window: {e}"))
}

/// Root GPUI view hosted inside the borderless always-on-top System PiP / Notch HUD window.
pub struct CuaPipWindowView {
    pub shared: Arc<RwLock<CuaPipSharedState>>,
    action_tx: tokio::sync::mpsc::UnboundedSender<CuaPipAction>,
    focus_handle: FocusHandle,
    hovered: bool,
    last_applied_presentation: CuaPipPresentationMode,
    viewport_bounds: Arc<std::sync::Mutex<Option<Bounds<Pixels>>>>,
    active_mouse_button: Option<MouseButton>,
    last_mouse_move_at: Option<Instant>,
}

impl CuaPipWindowView {
    pub fn new(
        shared: Arc<RwLock<CuaPipSharedState>>,
        action_tx: tokio::sync::mpsc::UnboundedSender<CuaPipAction>,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_mode = shared.read().presentation;
        Self {
            shared,
            action_tx,
            focus_handle: cx.focus_handle(),
            hovered: false,
            last_applied_presentation: initial_mode,
            viewport_bounds: Arc::new(std::sync::Mutex::new(None)),
            active_mouse_button: None,
            last_mouse_move_at: None,
        }
    }

    fn map_pointer_coords(&self, pos: Point<Pixels>) -> NormalizedPointerCoords {
        let display = self.shared.read().display_mapping();
        if let Ok(guard) = self.viewport_bounds.lock() {
            if let Some(b) = *guard {
                return map_viewport_point_to_remote(
                    f32::from(pos.x),
                    f32::from(pos.y),
                    f32::from(b.origin.x),
                    f32::from(b.origin.y),
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                    &display,
                    ViewportFitMode::Fit,
                );
            }
        }
        NormalizedPointerCoords {
            nx: 0.5,
            ny: 0.5,
            logical_x: (display.logical_width * 0.5).round() as i32,
            logical_y: (display.logical_height * 0.5).round() as i32,
            display_id: 0,
            inside_frame: true,
        }
    }

    fn handle_viewport_mouse_down(
        &mut self,
        button: MouseButton,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (window_id, mode) = {
            let s = self.shared.read();
            (s.window_id.clone(), s.mode)
        };
        if mode != CuaPipDisplayMode::Interactive {
            if button == MouseButton::Left {
                let _ = self.action_tx.send(CuaPipAction::SetInteractive {
                    window_id,
                    interactive: true,
                });
                window.focus(&self.focus_handle);
                cx.notify();
            }
            return;
        }
        window.focus(&self.focus_handle);
        self.active_mouse_button = Some(button);
        let coords = self.map_pointer_coords(ev.position);
        let click_count = ev.click_count.clamp(1, 255) as u8;
        let _ = self.action_tx.send(CuaPipAction::PointerEvent {
            window_id,
            action: "down".to_string(),
            button: Some(pointer_button_str(button).to_string()),
            click_count,
            nx: coords.nx,
            ny: coords.ny,
            dx: None,
            dy: None,
            modifiers: gpui_modifiers_to_vec(ev.modifiers),
        });
    }

    fn handle_viewport_mouse_up(
        &mut self,
        button: MouseButton,
        ev: &MouseUpEvent,
        _cx: &mut Context<Self>,
    ) {
        if self.active_mouse_button == Some(button) {
            self.active_mouse_button = None;
        }
        let (window_id, mode) = {
            let s = self.shared.read();
            (s.window_id.clone(), s.mode)
        };
        if mode != CuaPipDisplayMode::Interactive {
            return;
        }
        let coords = self.map_pointer_coords(ev.position);
        let click_count = ev.click_count.clamp(1, 255) as u8;
        let _ = self.action_tx.send(CuaPipAction::PointerEvent {
            window_id,
            action: "up".to_string(),
            button: Some(pointer_button_str(button).to_string()),
            click_count,
            nx: coords.nx,
            ny: coords.ny,
            dx: None,
            dy: None,
            modifiers: gpui_modifiers_to_vec(ev.modifiers),
        });
    }

    fn handle_viewport_mouse_move(&mut self, ev: &MouseMoveEvent, _cx: &mut Context<Self>) {
        let (window_id, mode) = {
            let s = self.shared.read();
            (s.window_id.clone(), s.mode)
        };
        if mode != CuaPipDisplayMode::Interactive {
            return;
        }
        let now = Instant::now();
        if let Some(prev) = self.last_mouse_move_at {
            if now.duration_since(prev) < Duration::from_millis(8) {
                return;
            }
        }
        self.last_mouse_move_at = Some(now);
        let coords = self.map_pointer_coords(ev.position);
        let btn = ev
            .pressed_button
            .or(self.active_mouse_button)
            .map(|b| pointer_button_str(b).to_string());
        let _ = self.action_tx.send(CuaPipAction::PointerEvent {
            window_id,
            action: "move".to_string(),
            button: btn,
            click_count: 0,
            nx: coords.nx,
            ny: coords.ny,
            dx: None,
            dy: None,
            modifiers: gpui_modifiers_to_vec(ev.modifiers),
        });
    }

    fn handle_viewport_scroll(&mut self, ev: &ScrollWheelEvent, _cx: &mut Context<Self>) {
        let (window_id, mode) = {
            let s = self.shared.read();
            (s.window_id.clone(), s.mode)
        };
        if mode != CuaPipDisplayMode::Interactive {
            return;
        }
        let (dx, dy) = match ev.delta {
            ScrollDelta::Lines(p) => (p.x * 3.0, p.y * 3.0),
            ScrollDelta::Pixels(p) => (f32::from(p.x) / 24.0, f32::from(p.y) / 24.0),
        };
        if dx.abs() < 0.05 && dy.abs() < 0.05 {
            return;
        }
        let coords = self.map_pointer_coords(ev.position);
        let _ = self.action_tx.send(CuaPipAction::PointerEvent {
            window_id,
            action: "scroll".to_string(),
            button: None,
            click_count: 0,
            nx: coords.nx,
            ny: coords.ny,
            dx: Some(dx),
            dy: Some(dy),
            modifiers: gpui_modifiers_to_vec(ev.modifiers),
        });
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let (window_id, mode) = {
            let s = self.shared.read();
            (s.window_id.clone(), s.mode)
        };
        if mode != CuaPipDisplayMode::Interactive {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;
        // Control+Option (macOS) / Ctrl+Alt (Win/Linux) releases interactive takeover cleanly.
        if is_keyboard_release_chord(key, mods) {
            let _ = self
                .action_tx
                .send(CuaPipAction::HandBackToAgent { window_id });
            cx.notify();
            return;
        }
        let has_cmd_or_ctrl = mods.control || mods.platform || mods.alt;
        if is_special_remote_key(key) || has_cmd_or_ctrl {
            let _ = self.action_tx.send(CuaPipAction::KeyEvent {
                window_id,
                action: "press".to_string(),
                key: Some(normalize_remote_key_name(key)),
                text: None,
                modifiers: gpui_modifiers_to_vec(mods),
            });
        } else if let Some(ch) = ev.keystroke.key_char.as_deref().filter(|s| !s.is_empty()) {
            let _ = self.action_tx.send(CuaPipAction::KeyEvent {
                window_id,
                action: "text".to_string(),
                key: None,
                text: Some(ch.to_string()),
                modifiers: Vec::new(),
            });
        }
    }

    fn render_compact_notch_pill(
        &mut self,
        snap: &CuaPipSharedState,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_interactive = snap.mode == CuaPipDisplayMode::Interactive;
        let is_checkpoint = matches!(snap.status, CuaPipStatus::HumanCheckpoint { .. });
        let indicator_col = if is_checkpoint || snap.paused {
            0xF59E0B
        } else if is_interactive {
            0x22C55E
        } else {
            0x10B981
        };
        let border_col = if is_checkpoint {
            rgb(0xF59E0B)
        } else if is_interactive {
            rgb(0x22C55E)
        } else {
            rgb(snap.source_color_hex)
        };

        let wid_expand = snap.window_id.clone();
        let wid_mode = snap.window_id.clone();
        let wid_pause = snap.window_id.clone();
        let wid_stop = snap.window_id.clone();
        let wid_close = snap.window_id.clone();
        let wid_clear_draw = snap.window_id.clone();
        let wid_confirm_ok = snap.window_id.clone();
        let wid_confirm_no = snap.window_id.clone();
        let wid_confirm_hover = snap.window_id.clone();
        let chat_stop = snap.bound_chat_id;
        let next_interactive = !is_interactive;
        let next_paused = !snap.paused;
        let has_yield = snap.human_yielded_banner.is_some();

        let step_ticker = snap
            .human_yielded_banner
            .clone()
            .or_else(|| snap.active_step_label.clone())
            .or_else(|| {
                if snap.paused {
                    Some(tr_str(lang, "已暂停", "Paused").to_string())
                } else if is_interactive {
                    Some(tr_str(lang, "人工接管中", "Takeover").to_string())
                } else if snap.target_idle {
                    Some(tr_str(lang, "等待画面", "Idle").to_string())
                } else {
                    Some(tr_str(lang, "AI 操控中", "AI Active").to_string())
                }
            })
            .unwrap_or_default();

        let notch_border = if has_yield || snap.pending_confirm.is_some() {
            rgb(0xF59E0B)
        } else {
            border_col
        };

        div()
            .id("cua-notch-pill-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .px(px(10.0))
            .bg(rgba(0x090E1AF5))
            .border_2()
            .border_color(notch_border)
            .rounded(px(22.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(5.0))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                this.handle_key_down(ev, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .window_control_area(WindowControlArea::Drag)
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .w(px(8.0))
                            .h(px(8.0))
                            .flex_shrink_0()
                            .rounded(px(999.0))
                            .bg(rgb(if has_yield { 0xF59E0B } else { indicator_col })),
                    )
                    .when(!snap.interaction_mode_label.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.5))
                                .py(px(1.0))
                                .rounded(px(4.5))
                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                    snap.interaction_mode_color_hex,
                                    0.28,
                                ))
                                .text_size(px(9.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xF8FAFC))
                                .child(snap.interaction_mode_label.clone()),
                        )
                    })
                    .child(
                        div()
                            .truncate()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .child(snap.title.clone()),
                    )
                    .when(!step_ticker.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(if has_yield {
                                    rgba(0x78350FE6)
                                } else {
                                    rgba(0xFFFFFF14)
                                })
                                .text_size(px(9.0))
                                .text_color(if has_yield {
                                    rgb(0xFEF3C7)
                                } else {
                                    rgb(0xCBD5E1)
                                })
                                .child(step_ticker),
                        )
                    })
                    .when(snap.active_draw_count > 0, |row| {
                        let wid_cd = wid_clear_draw.clone();
                        row.child(
                            div()
                                .id("cua-notch-clear-draw-btn")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .px(px(4.5))
                                .py(px(1.0))
                                .rounded(px(4.5))
                                .bg(rgba(0xF9731633))
                                .border_1()
                                .border_color(rgb(0xFB923C))
                                .text_size(px(8.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFEDD5))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let _ = this.action_tx.send(CuaPipAction::ClearDrawings {
                                            window_id: wid_cd.clone(),
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(format!(
                                    "{} {} ×",
                                    tr_str(lang, "标注", "Ink"),
                                    snap.active_draw_count
                                )),
                        )
                    })
                    .when_some(snap.key_combo_chip.clone(), |row, combo| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(rgba(0xF59E0B33))
                                .border_1()
                                .border_color(rgb(0xFBBF24))
                                .text_size(px(9.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFEF3C7))
                                .child(combo),
                        )
                    }),
            )
            .when_some(snap.pending_confirm.clone(), |row, conf| {
                let wid_ok = wid_confirm_ok.clone();
                let wid_no = wid_confirm_no.clone();
                let wid_hv = wid_confirm_hover.clone();
                row.child(
                    div()
                        .id("cua-notch-confirm-strip")
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(2.0))
                        .rounded(px(8.0))
                        .bg(rgba(0x78350FEE))
                        .border_1()
                        .border_color(rgb(0xF59E0B))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .on_hover(cx.listener(move |this, hovered: &bool, _, _| {
                            let _ = this.action_tx.send(CuaPipAction::SetConfirmHovered {
                                window_id: wid_hv.clone(),
                                hovered: *hovered,
                            });
                        }))
                        .child(
                            div()
                                .text_size(px(9.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFEF3C7))
                                .child(if conf.hovered {
                                    format!("{} (⏸)", conf.target_description)
                                } else {
                                    format!("{} {}s", conf.target_description, conf.remaining_secs)
                                }),
                        )
                        .child(
                            div()
                                .id("cua-notch-confirm-cancel")
                                .cursor_pointer()
                                .px(px(4.5))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(rgba(0xFFFFFF18))
                                .text_size(px(8.5))
                                .text_color(rgb(0xF8FAFC))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let _ = this.action_tx.send(CuaPipAction::ResolveConfirm {
                                            window_id: wid_no.clone(),
                                            approved: false,
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "取消", "No")),
                        )
                        .child(
                            div()
                                .id("cua-notch-confirm-ok")
                                .cursor_pointer()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(rgb(0xF59E0B))
                                .text_size(px(8.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0x0B1120))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let _ = this.action_tx.send(CuaPipAction::ResolveConfirm {
                                            window_id: wid_ok.clone(),
                                            approved: true,
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "允许", "Allow")),
                        ),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(rgba(0xFFFFFF0E))
                            .text_size(px(8.0))
                            .text_color(rgb(0x94A3B8))
                            .child("Esc×2"),
                    )
                    .child(
                        div()
                            .id("cua-notch-expand-btn")
                            .cursor_pointer()
                            .px(px(6.5))
                            .py(px(2.5))
                            .rounded(px(8.0))
                            .bg(rgba(0xFFFFFF18))
                            .hover(|s| s.bg(rgba(0xFFFFFF2E)))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.shared.write().presentation =
                                        CuaPipPresentationMode::ExpandedPip;
                                    this.last_applied_presentation =
                                        CuaPipPresentationMode::ExpandedPip;
                                    window.resize(CuaPipPresentationMode::ExpandedPip.window_size());
                                    let _ = this.action_tx.send(CuaPipAction::SetPresentation {
                                        window_id: wid_expand.clone(),
                                        presentation: CuaPipPresentationMode::ExpandedPip,
                                    });
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "展开", "PiP")),
                    )
                    .child(
                        div()
                            .id("cua-notch-pause-btn")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.5))
                            .rounded(px(8.0))
                            .bg(if snap.paused {
                                rgb(0xF59E0B)
                            } else {
                                rgba(0xFFFFFF16).into()
                            })
                            .hover(|s| s.opacity(0.9))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if snap.paused {
                                rgb(0x0B1120)
                            } else {
                                rgb(0xE2E8F0)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let _ = this.action_tx.send(CuaPipAction::TogglePause {
                                        window_id: wid_pause.clone(),
                                        paused: next_paused,
                                    });
                                    cx.notify();
                                }),
                            )
                            .child(if snap.paused {
                                tr_str(lang, "继续", "Resume")
                            } else {
                                tr_str(lang, "暂停", "Pause")
                            }),
                    )
                    .child(
                        div()
                            .id("cua-notch-mode-btn")
                            .cursor_pointer()
                            .px(px(6.5))
                            .py(px(2.5))
                            .rounded(px(8.0))
                            .bg(if is_interactive {
                                rgb(0x22C55E)
                            } else {
                                rgb(snap.palette.accent)
                            })
                            .hover(|s| s.opacity(0.9))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if next_interactive {
                                        let _ = this.action_tx.send(CuaPipAction::SetInteractive {
                                            window_id: wid_mode.clone(),
                                            interactive: true,
                                        });
                                    } else {
                                        let _ = this.action_tx.send(CuaPipAction::HandBackToAgent {
                                            window_id: wid_mode.clone(),
                                        });
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(if is_interactive {
                                tr_str(lang, "交还", "Hand Back")
                            } else {
                                tr_str(lang, "接管", "Take Over")
                            }),
                    )
                    .child(
                        div()
                            .id("cua-notch-stop-btn")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.5))
                            .rounded(px(8.0))
                            .bg(rgb(0xDC2626))
                            .hover(|s| s.opacity(0.9))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let _ = this.action_tx.send(CuaPipAction::StopAgentTurn {
                                        chat_id: chat_stop,
                                        window_id: wid_stop.clone(),
                                    });
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "停止", "Stop")),
                    )
                    .child(
                        div()
                            .id("cua-notch-close-btn")
                            .cursor_pointer()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(999.0))
                            .bg(rgba(0xFFFFFF12))
                            .hover(|s| s.bg(rgba(0xEF444466)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, _| {
                                    let _ = this.action_tx.send(CuaPipAction::Close {
                                        window_id: wid_close.clone(),
                                    });
                                    window.remove_window();
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Close,
                                10.0,
                                rgb(0xF8FAFC).into(),
                            )),
                    ),
            )
            .into_any_element()
    }
}

impl Focusable for CuaPipWindowView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CuaPipWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::defer_drop_evicted_render_images(window);
        let snap = self.shared.read().clone();
        if snap.presentation != self.last_applied_presentation {
            self.last_applied_presentation = snap.presentation;
            window.resize(snap.presentation.window_size());
        }
        let lang = if snap.is_zh { "zh-CN" } else { "en" };

        if snap.presentation == CuaPipPresentationMode::CompactNotchPill {
            return self.render_compact_notch_pill(&snap, lang, cx);
        }

        let pal = snap.palette;
        let is_interactive = snap.mode == CuaPipDisplayMode::Interactive;
        let is_checkpoint = matches!(snap.status, CuaPipStatus::HumanCheckpoint { .. });
        let is_active_ai = !is_interactive && !snap.paused && !matches!(snap.status, CuaPipStatus::Closed(_));

        let display_spec = snap.display_mapping();
        let frame_rect = self
            .viewport_bounds
            .lock()
            .ok()
            .and_then(|g| *g)
            .map(|b| {
                compute_rendered_image_rect(
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                    display_spec.logical_width,
                    display_spec.logical_height,
                    ViewportFitMode::Fit,
                )
            });

        let vp_bounds_tracker = self.viewport_bounds.clone();
        let bounds_canvas = canvas(
            |bounds, _, _| bounds,
            move |bounds, _, _, _| {
                if let Ok(mut g) = vp_bounds_tracker.lock() {
                    *g = Some(bounds);
                }
            },
        )
        .absolute()
        .inset_0();

        let body_media: AnyElement = if let Some(ref frame) = snap.latest_frame {
            img(ImageSource::Render(Arc::clone(frame)))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            let (headline, detail, accent_hex) = match &snap.status {
                CuaPipStatus::Connecting | CuaPipStatus::Live => (
                    tr_str(lang, "正在连接实时窗口流...", "Connecting live window stream...")
                        .to_string(),
                    tr_str(
                        lang,
                        "等待第一帧真实画面到达（不显示占位伪画面）",
                        "Waiting for first live frame from target window",
                    )
                    .to_string(),
                    snap.source_color_hex,
                ),
                CuaPipStatus::PermissionRequired(msg) => (
                    tr_str(lang, "需要屏幕录制权限", "Screen Recording Permission Required")
                        .to_string(),
                    msg.clone(),
                    0xF59E0B,
                ),
                CuaPipStatus::Unavailable(msg) => (
                    tr_str(lang, "实时画面流当前不可用", "Live Stream Unavailable").to_string(),
                    msg.clone(),
                    0xEF4444,
                ),
                CuaPipStatus::HumanCheckpoint { reason, message } => (
                    format!(
                        "{}: {reason}",
                        tr_str(lang, "需要人工接管", "Human Checkpoint")
                    ),
                    message.clone(),
                    0xF59E0B,
                ),
                CuaPipStatus::Closed(reason) => (
                    tr_str(lang, "窗口流已结束", "Stream Closed").to_string(),
                    reason.clone(),
                    0x64748B,
                ),
            };
            div()
                .size_full()
                .bg(rgb(0x070B14))
                .p(px(16.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(tg_icon(IconName::ComputerDesktop, 28.0, accent_hex))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xF1F5F9))
                        .child(headline),
                )
                .child(
                    div()
                        .max_w(px(300.0))
                        .text_size(px(10.5))
                        .text_color(rgb(0x94A3B8))
                        .child(detail),
                )
                .into_any_element()
        };

        let wid_open_chat = snap.window_id.clone();
        let wid_timeline = snap.window_id.clone();
        let wid_focus_app = snap.window_id.clone();
        let wid_notch = snap.window_id.clone();
        let wid_pause = snap.window_id.clone();
        let wid_mode = snap.window_id.clone();
        let wid_stop = snap.window_id.clone();
        let wid_close = snap.window_id.clone();
        let wid_clear_draw = snap.window_id.clone();
        let wid_confirm_ok = snap.window_id.clone();
        let wid_confirm_no = snap.window_id.clone();
        let wid_confirm_hover = snap.window_id.clone();
        let chat_id_open = snap.bound_chat_id;
        let chat_id_tl = snap.bound_chat_id;
        let chat_id_stop = snap.bound_chat_id;
        let next_interactive = !is_interactive;
        let next_paused = !snap.paused;

        let visible_cursors = filter_cursors_for_cua_viewport(&snap.agent_cursors, is_interactive);
        let cursor_layer = render_agent_cursors_overlay_layer(
            &visible_cursors,
            frame_rect,
            &pal,
            lang,
            "cua-pip-cursor",
            true,
        );

        let border_col = if is_checkpoint
            || snap.human_yielded_banner.is_some()
            || snap.pending_confirm.is_some()
        {
            rgb(0xF59E0B)
        } else if snap.paused {
            rgb(0xF59E0B)
        } else if is_interactive {
            rgb(0x22C55E)
        } else if is_active_ai {
            rgb(0x10B981)
        } else {
            rgb(snap.source_color_hex)
        };

        let frame_liveness = if snap.target_idle {
            tr_str(lang, "静止", "Idle").to_string()
        } else if snap.fps_estimate >= 0.5 {
            format!("{:.0}fps", snap.fps_estimate)
        } else if snap.last_frame_age_ms > 0 {
            format!("{}ms", snap.last_frame_age_ms)
        } else {
            String::new()
        };

        let chord_hint = keyboard_release_chord_hint(snap.is_zh);

        div()
            .id("cua-system-pip-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .bg(rgb(0x050811))
            .border_2()
            .border_color(border_col)
            .rounded(px(12.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.hovered != *hovered {
                    this.hovered = *hovered;
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                this.handle_key_down(ev, cx);
            }))
            .child(
                // Always-visible sleek top HUD bar for immediate Take Over / Pause / Stop / App / Chat controls
                div()
                    .id("cua-pip-hover-titlebar")
                    .w_full()
                    .h(px(30.0))
                    .flex_shrink_0()
                    .px(px(7.0))
                    .bg(rgba(0x0B1120F2))
                    .border_b_1()
                    .border_color(rgba(0xFFFFFF20))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .window_control_area(WindowControlArea::Drag)
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .flex_shrink_0()
                                    .rounded(px(999.0))
                                    .bg(if is_interactive {
                                        rgb(0x22C55E)
                                    } else if snap.paused
                                        || is_checkpoint
                                        || snap.human_yielded_banner.is_some()
                                    {
                                        rgb(0xF59E0B)
                                    } else {
                                        rgb(0x10B981)
                                    }),
                            )
                            .when(!snap.interaction_mode_label.is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(4.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                            snap.interaction_mode_color_hex,
                                            0.28,
                                        ))
                                        .text_size(px(8.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(0xF8FAFC))
                                        .child(snap.interaction_mode_label.clone()),
                                )
                            })
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xF8FAFC))
                                    .child(snap.title.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(2.5))
                            .child(
                                div()
                                    .id("cua-pip-mode-btn")
                                    .cursor_pointer()
                                    .px(px(5.5))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(if is_interactive {
                                        rgb(0x16A34A)
                                    } else {
                                        rgb(pal.accent)
                                    })
                                    .hover(|s| s.opacity(0.9))
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            if next_interactive {
                                                let _ = this.action_tx.send(
                                                    CuaPipAction::SetInteractive {
                                                        window_id: wid_mode.clone(),
                                                        interactive: true,
                                                    },
                                                );
                                                window.focus(&this.focus_handle);
                                            } else {
                                                let _ = this.action_tx.send(
                                                    CuaPipAction::HandBackToAgent {
                                                        window_id: wid_mode.clone(),
                                                    },
                                                );
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(if is_interactive {
                                        tr_str(lang, "交还", "Back")
                                    } else {
                                        tr_str(lang, "接管", "Take")
                                    }),
                            )
                            .child(
                                div()
                                    .id("cua-pip-pause-btn")
                                    .cursor_pointer()
                                    .px(px(5.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(if snap.paused {
                                        rgb(0xF59E0B)
                                    } else {
                                        rgba(0xFFFFFF14).into()
                                    })
                                    .hover(|s| s.opacity(0.9))
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if snap.paused {
                                        rgb(0x0B1120)
                                    } else {
                                        rgb(0xE2E8F0)
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let _ = this.action_tx.send(CuaPipAction::TogglePause {
                                                window_id: wid_pause.clone(),
                                                paused: next_paused,
                                            });
                                            cx.notify();
                                        }),
                                    )
                                    .child(if snap.paused {
                                        tr_str(lang, "继续", "Run")
                                    } else {
                                        tr_str(lang, "暂停", "Pause")
                                    }),
                            )
                            .child(
                                div()
                                    .id("cua-pip-stop-btn")
                                    .cursor_pointer()
                                    .px(px(5.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(rgb(0xDC2626))
                                    .hover(|s| s.opacity(0.9))
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let _ = this.action_tx.send(CuaPipAction::StopAgentTurn {
                                                chat_id: chat_id_stop,
                                                window_id: wid_stop.clone(),
                                            });
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "停止", "Stop")),
                            )
                            .when(snap.can_focus_target_app, |row| {
                                row.child(
                                    div()
                                        .id("cua-pip-focus-app-btn")
                                        .cursor_pointer()
                                        .px(px(4.5))
                                        .py(px(2.0))
                                        .rounded(px(5.0))
                                        .bg(rgba(0xFFFFFF14))
                                        .hover(|s| s.bg(rgba(0xFFFFFF28)))
                                        .text_size(px(9.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0xE2E8F0))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, _| {
                                                let _ = this.action_tx.send(
                                                    CuaPipAction::FocusTargetApp {
                                                        window_id: wid_focus_app.clone(),
                                                    },
                                                );
                                            }),
                                        )
                                        .child(tr_str(lang, "原窗", "App")),
                                )
                            })
                            .child(
                                div()
                                    .id("cua-pip-notch-btn")
                                    .cursor_pointer()
                                    .px(px(4.5))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(rgba(0xFFFFFF12))
                                    .hover(|s| s.bg(rgba(0xFFFFFF26)))
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xCBD5E1))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            this.shared.write().presentation =
                                                CuaPipPresentationMode::CompactNotchPill;
                                            this.last_applied_presentation =
                                                CuaPipPresentationMode::CompactNotchPill;
                                            window.resize(
                                                CuaPipPresentationMode::CompactNotchPill
                                                    .window_size(),
                                            );
                                            let _ =
                                                this.action_tx.send(CuaPipAction::SetPresentation {
                                                    window_id: wid_notch.clone(),
                                                    presentation:
                                                        CuaPipPresentationMode::CompactNotchPill,
                                                });
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "灵动", "Pill")),
                            )
                            .child(
                                div()
                                    .id("cua-pip-open-chat-btn")
                                    .cursor_pointer()
                                    .px(px(4.5))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(rgba(0xFFFFFF12))
                                    .hover(|s| s.bg(rgba(0xFFFFFF26)))
                                    .text_size(px(9.0))
                                    .text_color(rgb(0xE2E8F0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, _| {
                                            let _ = this.action_tx.send(CuaPipAction::OpenChat {
                                                chat_id: chat_id_open,
                                                window_id: wid_open_chat.clone(),
                                            });
                                        }),
                                    )
                                    .child(tr_str(lang, "对话", "Chat")),
                            )
                            .child(
                                div()
                                    .id("cua-pip-close-btn")
                                    .cursor_pointer()
                                    .w(px(19.0))
                                    .h(px(19.0))
                                    .rounded(px(5.0))
                                    .bg(rgba(0xFFFFFF12))
                                    .hover(|s| s.bg(rgba(0xEF444466)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, _| {
                                            let _ = this.action_tx.send(CuaPipAction::Close {
                                                window_id: wid_close.clone(),
                                            });
                                            window.remove_window();
                                        }),
                                    )
                                    .child(openbot_stage_icon(
                                        OpenBotStageIcon::Close,
                                        10.0,
                                        rgb(0xF8FAFC).into(),
                                    )),
                            ),
                    ),
            )
            .when_some(snap.human_yielded_banner.clone(), |root, yield_msg| {
                root.child(
                    div()
                        .id("cua-pip-human-yield-banner")
                        .w_full()
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.5))
                        .bg(rgba(0x78350FE6))
                        .border_b_1()
                        .border_color(rgb(0xF59E0B))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(9.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFEF3C7))
                                .child(yield_msg),
                        )
                        .child(
                            div()
                                .text_size(px(8.5))
                                .text_color(rgb(0xFDE68A))
                                .child("Esc×2"),
                        ),
                )
            })
            .when_some(snap.pending_confirm.clone(), |root, conf| {
                let wid_ok = wid_confirm_ok.clone();
                let wid_no = wid_confirm_no.clone();
                let wid_hv = wid_confirm_hover.clone();
                let pct = conf.progress.clamp(0.0, 1.0);
                root.child(
                    div()
                        .id("cua-pip-confirm-strip")
                        .w_full()
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(4.5))
                        .bg(rgba(0x78350FF0))
                        .border_b_1()
                        .border_color(rgb(0xF59E0B))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .on_hover(cx.listener(move |this, hovered: &bool, _, _| {
                            let _ = this.action_tx.send(CuaPipAction::SetConfirmHovered {
                                window_id: wid_hv.clone(),
                                hovered: *hovered,
                            });
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xFEF3C7))
                                        .child(format!(
                                            "{} · {} ({})",
                                            conf.target_description,
                                            conf.risk_reason,
                                            if conf.hovered {
                                                tr_str(lang, "悬停暂停", "Paused").to_string()
                                            } else {
                                                format!("{}s", conf.remaining_secs)
                                            }
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .id("cua-pip-confirm-cancel")
                                                .cursor_pointer()
                                                .px(px(5.5))
                                                .py(px(1.5))
                                                .rounded(px(4.5))
                                                .bg(rgba(0xFFFFFF18))
                                                .text_size(px(9.0))
                                                .text_color(rgb(0xF8FAFC))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        let _ = this.action_tx.send(
                                                            CuaPipAction::ResolveConfirm {
                                                                window_id: wid_no.clone(),
                                                                approved: false,
                                                            },
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(lang, "取消", "Cancel")),
                                        )
                                        .child(
                                            div()
                                                .id("cua-pip-confirm-approve")
                                                .cursor_pointer()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded(px(4.5))
                                                .bg(rgb(0xF59E0B))
                                                .text_size(px(9.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(0x0B1120))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        let _ = this.action_tx.send(
                                                            CuaPipAction::ResolveConfirm {
                                                                window_id: wid_ok.clone(),
                                                                approved: true,
                                                            },
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(lang, "确认", "Confirm")),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(2.5))
                                .rounded(px(2.0))
                                .bg(rgba(0xFFFFFF22))
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(pct))
                                        .rounded(px(2.0))
                                        .bg(rgb(0xFBBF24)),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .id("cua-pip-viewport")
                    .relative()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            this.handle_viewport_mouse_down(MouseButton::Left, ev, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            this.handle_viewport_mouse_down(MouseButton::Right, ev, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            this.handle_viewport_mouse_down(MouseButton::Middle, ev, window, cx);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                            this.handle_viewport_mouse_up(MouseButton::Left, ev, cx);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                            this.handle_viewport_mouse_up(MouseButton::Right, ev, cx);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Middle,
                        cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                            this.handle_viewport_mouse_up(MouseButton::Middle, ev, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        this.handle_viewport_mouse_move(ev, cx);
                    }))
                    .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                        this.handle_viewport_scroll(ev, cx);
                    }))
                    .child(body_media)
                    .child(bounds_canvas)
                    .when_some(cursor_layer, |vp, layer| vp.child(layer)),
            )
            .child(
                // Compact bottom live status ticker (source badge, active action, key-combo, timeline, FPS)
                div()
                    .id("cua-pip-status-ticker")
                    .w_full()
                    .h(px(22.0))
                    .flex_shrink_0()
                    .px(px(7.0))
                    .bg(rgba(0x090E1AF0))
                    .border_t_1()
                    .border_color(rgba(0xFFFFFF16))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(5.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(4.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                        snap.source_color_hex,
                                        0.24,
                                    ))
                                    .text_size(px(8.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xE2E8F0))
                                    .child(snap.source_badge.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(9.0))
                                    .text_color(rgb(0xCBD5E1))
                                    .child(snap.active_step_label.clone().unwrap_or_else(|| {
                                        if snap.paused {
                                            tr_str(lang, "已暂停助手", "Agent paused").to_string()
                                        } else if is_interactive {
                                            tr_str(lang, "接管中 · 直连输入", "Takeover active")
                                                .to_string()
                                        } else {
                                            tr_str(lang, "实时观测中", "Live view").to_string()
                                        }
                                    })),
                            )
                            .when_some(snap.delivery_chip.clone(), |row, deliv| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(3.5))
                                        .py(px(0.5))
                                        .rounded(px(3.5))
                                        .bg(rgba(0x10B98128))
                                        .text_size(px(8.0))
                                        .text_color(rgb(0xA7F3D0))
                                        .child(deliv),
                                )
                            })
                            .when_some(snap.key_combo_chip.clone(), |row, combo| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(4.0))
                                        .py(px(0.5))
                                        .rounded(px(3.5))
                                        .bg(rgba(0xF59E0B33))
                                        .border_1()
                                        .border_color(rgb(0xFBBF24))
                                        .text_size(px(8.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(0xFEF3C7))
                                        .child(combo),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .when(snap.active_draw_count > 0, |row| {
                                let wid_cd = wid_clear_draw.clone();
                                row.child(
                                    div()
                                        .id("cua-pip-clear-draw-btn")
                                        .cursor_pointer()
                                        .px(px(4.0))
                                        .py(px(0.5))
                                        .rounded(px(3.5))
                                        .bg(rgba(0xF9731630))
                                        .text_size(px(8.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xFFEDD5))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                let _ = this.action_tx.send(
                                                    CuaPipAction::ClearDrawings {
                                                        window_id: wid_cd.clone(),
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(format!(
                                            "{} {} ×",
                                            tr_str(lang, "标注", "Ink"),
                                            snap.active_draw_count
                                        )),
                                )
                            })
                            .child(
                                div()
                                    .px(px(3.5))
                                    .py(px(0.5))
                                    .rounded(px(3.5))
                                    .bg(rgba(0xFFFFFF10))
                                    .text_size(px(8.0))
                                    .text_color(rgb(0x94A3B8))
                                    .child("Esc×2"),
                            )
                            .when(is_interactive, |row| {
                                row.child(
                                    div()
                                        .px(px(4.0))
                                        .py(px(0.5))
                                        .rounded(px(3.5))
                                        .bg(rgba(0xF59E0B22))
                                        .text_size(px(8.0))
                                        .text_color(rgb(0xFDE68A))
                                        .child(chord_hint),
                                )
                            })
                            .child(
                                div()
                                    .id("cua-pip-timeline-btn")
                                    .cursor_pointer()
                                    .px(px(4.5))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(rgba(0xFFFFFF12))
                                    .hover(|s| s.bg(rgba(0xFFFFFF26)))
                                    .text_size(px(8.5))
                                    .text_color(rgb(0xCBD5E1))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, _| {
                                            let _ = this.action_tx.send(CuaPipAction::OpenTimeline {
                                                chat_id: chat_id_tl,
                                                window_id: wid_timeline.clone(),
                                            });
                                        }),
                                    )
                                    .child(if snap.trajectory_steps_count > 0 {
                                        format!("{} {}", tr_str(lang, "轨迹", "Log"), snap.trajectory_steps_count)
                                    } else {
                                        tr_str(lang, "轨迹", "Log").to_string()
                                    }),
                            )
                            .when(!frame_liveness.is_empty(), |row| {
                                row.child(
                                    div()
                                        .text_size(px(8.5))
                                        .text_color(rgb(0x94A3B8))
                                        .child(frame_liveness),
                                )
                            }),
                    ),
            )
            .when_some(
                match &snap.status {
                    CuaPipStatus::HumanCheckpoint { reason, message } => {
                        Some((reason.clone(), message.clone()))
                    }
                    _ => None,
                },
                |root, (reason, message)| {
                    root.child(
                        div()
                            .id("cua-pip-checkpoint-banner")
                            .absolute()
                            .bottom(px(30.0))
                            .left(px(8.0))
                            .right(px(8.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(rgba(0x78350FE8))
                            .border_1()
                            .border_color(rgb(0xF59E0B))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFEF3C7))
                                    .child(format!("{reason}: {message}")),
                            ),
                    )
                },
            )
            .into_any_element()
    }
}

