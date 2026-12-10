//! Borderless Always-on-Top System Picture-in-Picture (PiP) GPUI Window for Live CUA 2.0 Streams.
//!
//! Pops any chat-bound CUA software stream (Local Single-Window, Lume VM, Docker Sandbox, or
//! Remote Node) out into a system-level floating GPUI window (`WindowKind::PopUp`) so the user can
//! monitor or take over the Agent's software over any OS application, with a hover title bar
//! (`Open Chat`, `Watch / Control`, `Hand Back`, `Close`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::AgentCursorPresenceDto;
use parking_lot::RwLock;

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::theme::{IconName, tg_icon};
use crate::views::computer_workbench::remote_viewer::cursors::render_agent_cursors_overlay_layer;
use crate::views::computer_workbench::remote_viewer::geometry::{
    DisplayMappingSpec, NormalizedPointerCoords, ViewportFitMode, compute_rendered_image_rect,
    map_viewport_point_to_remote,
};
use crate::views::computer_workbench::remote_viewer::input_codec::{
    gpui_modifiers_to_vec, is_special_remote_key, normalize_remote_key_name, pointer_button_str,
};
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

/// Default geometry for the always-on-top CUA PiP floating window.
pub const CUA_PIP_DEFAULT_W: f32 = 420.0;
pub const CUA_PIP_DEFAULT_H: f32 = 280.0;
pub const CUA_PIP_MIN_W: f32 = 280.0;
pub const CUA_PIP_MIN_H: f32 = 180.0;
const CUA_PIP_SCREEN_MARGIN_PX: f32 = 24.0;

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

/// Thread-safe live state synchronized from `AppShell` into an open [`CuaPipWindowView`].
#[derive(Clone)]
pub struct CuaPipSharedState {
    pub window_id: String,
    pub bound_chat_id: u64,
    pub title: String,
    pub source_badge: String,
    pub source_color_hex: u32,
    pub mode: CuaPipDisplayMode,
    pub controller: String,
    pub status: CuaPipStatus,
    pub latest_frame: Option<Arc<gpui::RenderImage>>,
    pub frame_width: u32,
    pub frame_height: u32,
    pub agent_cursors: Vec<AgentCursorPresenceDto>,
    pub fps_estimate: f32,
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
            controller: "agent".to_string(),
            status: CuaPipStatus::Connecting,
            latest_frame: None,
            frame_width: 0,
            frame_height: 0,
            agent_cursors: Vec::new(),
            fps_estimate: 0.0,
            is_zh,
            palette,
        }
    }

    pub fn display_mapping(&self) -> DisplayMappingSpec {
        let w = self.frame_width.max(640);
        let h = self.frame_height.max(360);
        DisplayMappingSpec::from_explicit(0, 0, 0, w, h, w, h, 100)
    }
}

/// Actions emitted from the detached always-on-top PiP window back to `AppShell`.
#[derive(Debug, Clone, PartialEq)]
pub enum CuaPipAction {
    OpenChat {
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
    PointerEvent {
        window_id: String,
        action: String,
        button: Option<String>,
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

/// Builds platform [`WindowOptions`] for a borderless always-on-top CUA PiP floating window
/// anchored neatly in the bottom-right corner of the primary display.
pub fn build_cua_pip_window_options(cx: &App) -> WindowOptions {
    let win_size = size(px(CUA_PIP_DEFAULT_W), px(CUA_PIP_DEFAULT_H));
    let bounds = if let Some(display) = cx.primary_display() {
        let db = display.bounds();
        let x = (f32::from(db.origin.x) + f32::from(db.size.width)
            - CUA_PIP_DEFAULT_W
            - CUA_PIP_SCREEN_MARGIN_PX)
            .max(f32::from(db.origin.x) + CUA_PIP_SCREEN_MARGIN_PX);
        let y = (f32::from(db.origin.y) + f32::from(db.size.height)
            - CUA_PIP_DEFAULT_H
            - CUA_PIP_SCREEN_MARGIN_PX * 2.0)
            .max(f32::from(db.origin.y) + CUA_PIP_SCREEN_MARGIN_PX);
        Bounds::new(point(px(x), px(y)), win_size)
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
        is_resizable: true,
        is_minimizable: false,
        display_id: None,
        window_background: WindowBackgroundAppearance::Opaque,
        app_id: Some("com.fabushi.cua-pip".to_string()),
        window_min_size: Some(size(px(CUA_PIP_MIN_W), px(CUA_PIP_MIN_H))),
        window_decorations: Some(WindowDecorations::Client),
        tabbing_identifier: None,
    }
}

/// Opens a new always-on-top System PiP GPUI window bound to `shared` and returns its handle.
pub fn open_cua_pip_window(
    shared: Arc<RwLock<CuaPipSharedState>>,
    action_tx: tokio::sync::mpsc::UnboundedSender<CuaPipAction>,
    cx: &mut App,
) -> Result<WindowHandle<CuaPipWindowView>, String> {
    let options = build_cua_pip_window_options(cx);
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

/// Root GPUI view hosted inside the borderless always-on-top System PiP window.
pub struct CuaPipWindowView {
    pub shared: Arc<RwLock<CuaPipSharedState>>,
    action_tx: tokio::sync::mpsc::UnboundedSender<CuaPipAction>,
    focus_handle: FocusHandle,
    hovered: bool,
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
        Self {
            shared,
            action_tx,
            focus_handle: cx.focus_handle(),
            hovered: false,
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
            // In Watch mode, left-click smoothly engages Interactive takeover.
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
        let _ = self.action_tx.send(CuaPipAction::PointerEvent {
            window_id,
            action: "down".to_string(),
            button: Some(pointer_button_str(button).to_string()),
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
        let _ = self.action_tx.send(CuaPipAction::PointerEvent {
            window_id,
            action: "up".to_string(),
            button: Some(pointer_button_str(button).to_string()),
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
            if now.duration_since(prev) < Duration::from_millis(24) {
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
            nx: coords.nx,
            ny: coords.ny,
            dx: Some(dx),
            dy: Some(dy),
            modifiers: gpui_modifiers_to_vec(ev.modifiers),
        });
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, _cx: &mut Context<Self>) {
        let (window_id, mode) = {
            let s = self.shared.read();
            (s.window_id.clone(), s.mode)
        };
        if mode != CuaPipDisplayMode::Interactive {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;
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
        let lang = if snap.is_zh { "zh-CN" } else { "en" };
        let pal = snap.palette;
        let is_interactive = snap.mode == CuaPipDisplayMode::Interactive;
        let is_checkpoint = matches!(snap.status, CuaPipStatus::HumanCheckpoint { .. });
        let show_bar = self.hovered || is_interactive || is_checkpoint;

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
        let chat_id_open = snap.bound_chat_id;
        let wid_mode = snap.window_id.clone();
        let wid_close = snap.window_id.clone();
        let next_interactive = !is_interactive;

        let cursor_layer = render_agent_cursors_overlay_layer(
            &snap.agent_cursors,
            frame_rect,
            &pal,
            lang,
            "cua-pip-cursor",
            true,
        );

        let border_col = if is_checkpoint {
            rgb(0xF59E0B)
        } else if is_interactive {
            rgb(0x22C55E)
        } else {
            rgb(snap.source_color_hex)
        };

        div()
            .id("cua-system-pip-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .bg(rgb(0x050811))
            .border_1()
            .border_color(border_col)
            .rounded(px(10.0))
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
            .when(show_bar, |root| {
                root.child(
                    div()
                        .id("cua-pip-hover-titlebar")
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(34.0))
                        .px(px(8.0))
                        .bg(rgba(0x0B1120E6))
                        .border_b_1()
                        .border_color(rgba(0xFFFFFF20))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .h_full()
                                .window_control_area(WindowControlArea::Drag)
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(7.0))
                                        .h(px(7.0))
                                        .rounded(px(999.0))
                                        .bg(if is_interactive {
                                            rgb(0x22C55E)
                                        } else {
                                            rgb(snap.source_color_hex)
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                            snap.source_color_hex,
                                            0.26,
                                        ))
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xE2E8F0))
                                        .child(snap.source_badge.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.0))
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
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("cua-pip-open-chat-btn")
                                        .cursor_pointer()
                                        .px(px(7.0))
                                        .py(px(2.5))
                                        .rounded(px(6.0))
                                        .bg(rgba(0xFFFFFF16))
                                        .hover(|s| s.bg(rgba(0xFFFFFF2A)))
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0xE2E8F0))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, _| {
                                                let _ = this.action_tx.send(
                                                    CuaPipAction::OpenChat {
                                                        chat_id: chat_id_open,
                                                        window_id: wid_open_chat.clone(),
                                                    },
                                                );
                                            }),
                                        )
                                        .child(tr_str(lang, "打开对话", "Open Chat")),
                                )
                                .child(
                                    div()
                                        .id("cua-pip-mode-btn")
                                        .cursor_pointer()
                                        .px(px(7.0))
                                        .py(px(2.5))
                                        .rounded(px(6.0))
                                        .bg(if is_interactive {
                                            rgb(0x22C55E)
                                        } else {
                                            rgb(pal.accent)
                                        })
                                        .hover(|s| s.opacity(0.9))
                                        .text_size(px(10.0))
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
                                            tr_str(lang, "交还助手", "Hand Back")
                                        } else {
                                            tr_str(lang, "接管控制", "Control")
                                        }),
                                )
                                .child(
                                    div()
                                        .id("cua-pip-close-btn")
                                        .cursor_pointer()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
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
                                            11.0,
                                            rgb(0xF8FAFC).into(),
                                        )),
                                ),
                        ),
                )
            })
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
                            .bottom(px(8.0))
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
    }
}
