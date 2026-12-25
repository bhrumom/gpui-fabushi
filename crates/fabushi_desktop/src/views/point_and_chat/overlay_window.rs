//! Full-display transparent selection overlay GPUI window for **Fabushi Point and Chat (指向提问)**.
//!
//! Renders live over the desktop without freezing the screen:
//! - Crosshair cursor + edge-clamped trailing `Fabushi` pill (`+16px, +18px`).
//! - **Mode A (Live Smart Hover)**: `#0A84FF` `2px` rounded highlight frame (`r=6px`) with
//!   `rgba(10, 132, 255, 0.11)` fill and anchored `[AppName] · snippet` pill (+ hierarchy badge).
//! - **Mode B (Drag Marquee)**: seamless cutout scrim (`rgba(0, 0, 0, 0.24)`), `#0A84FF` border
//!   with 6px corner accents, and live `W × H` dimensions pill.

use std::sync::Arc;
use std::time::{Duration, Instant};

use fabushi_ui_specs::point_and_chat::{
    should_enter_drag_select, DisplayViewport, ScreenRect, DRAG_THRESHOLD_PX,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use parking_lot::RwLock;

use crate::i18n::tr_str;

use super::shared_state::{ActiveHoverHighlight, PointAndChatAction, PointAndChatSharedState};

const HOVER_EMIT_THROTTLE_MS: u64 = 35;
const SCROLL_STEP_COOLDOWN_MS: u64 = 75;
const SCROLL_STEP_THRESHOLD: f32 = 0.65;
const ACCENT_BLUE_HEX: u32 = 0x0A84FF;
const CURSOR_PILL_EST_W: f32 = 86.0;
const CURSOR_PILL_EST_H: f32 = 24.0;
const LABEL_PILL_EST_MAX_W: f32 = 340.0;
const DIMS_PILL_EST_W: f32 = 88.0;
const DIMS_PILL_EST_H: f32 = 22.0;

/// Full-display transparent overlay view capturing hover targets and drag-marquee selections.
pub struct PointOverlayView {
    shared: Arc<RwLock<PointAndChatSharedState>>,
    action_tx: tokio::sync::mpsc::UnboundedSender<PointAndChatAction>,
    display: DisplayViewport,
    focus_handle: FocusHandle,
    cursor_local: Option<Point<Pixels>>,
    drag_anchor_local: Option<Point<Pixels>>,
    is_dragging_marquee: bool,
    last_hover_emit_at: Option<Instant>,
    last_scroll_step_at: Option<Instant>,
    scroll_accumulator: f32,
    last_seen_version: u64,
    dismissed: bool,
    did_initial_focus: bool,
    _wake_task: Task<()>,
}

impl PointOverlayView {
    pub fn new(
        display: DisplayViewport,
        shared: Arc<RwLock<PointAndChatSharedState>>,
        action_tx: tokio::sync::mpsc::UnboundedSender<PointAndChatAction>,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_version = shared.read().version;
        let wake_notify = Arc::clone(&shared.read().wake_notify);
        let shared_watch = Arc::clone(&shared);
        let mut seen_version = initial_version;

        let wake_task = cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                let notified = wake_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if shared_watch.read().version == seen_version {
                    notified.await;
                }
                seen_version = shared_watch.read().version;
                let keep = weak
                    .update(app, |this, cx| {
                        this.last_seen_version = seen_version;
                        cx.notify();
                        !this.dismissed
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        });

        Self {
            shared,
            action_tx,
            display,
            focus_handle: cx.focus_handle(),
            cursor_local: None,
            drag_anchor_local: None,
            is_dragging_marquee: false,
            last_hover_emit_at: None,
            last_scroll_step_at: None,
            scroll_accumulator: 0.0,
            last_seen_version: initial_version,
            dismissed: false,
            did_initial_focus: false,
            _wake_task: wake_task,
        }
    }

    fn local_to_global(&self, local: Point<Pixels>) -> (f32, f32) {
        (
            self.display.bounds.x + f32::from(local.x),
            self.display.bounds.y + f32::from(local.y),
        )
    }

    fn display_local_bounds(&self) -> ScreenRect {
        ScreenRect::new(
            0.0,
            0.0,
            self.display.bounds.width.max(1.0),
            self.display.bounds.height.max(1.0),
        )
    }

    fn active_marquee_local(&self) -> Option<ScreenRect> {
        if !self.is_dragging_marquee {
            return None;
        }
        let anchor = self.drag_anchor_local?;
        let cursor = self.cursor_local?;
        let rect = ScreenRect::from_two_points(
            f32::from(anchor.x),
            f32::from(anchor.y),
            f32::from(cursor.x),
            f32::from(cursor.y),
        )
        .clamp_to(self.display_local_bounds());
        (rect.width >= 2.0 && rect.height >= 2.0).then_some(rect)
    }

    fn emit_cancel(&mut self, cx: &mut Context<Self>) {
        if self.dismissed {
            return;
        }
        self.dismissed = true;
        self.drag_anchor_local = None;
        self.is_dragging_marquee = false;
        let _ = self.action_tx.send(PointAndChatAction::CancelOverlay);
        cx.notify();
    }

    fn handle_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dismissed {
            return;
        }
        if !self.focus_handle.is_focused(window) {
            window.focus(&self.focus_handle);
        }
        self.cursor_local = Some(ev.position);

        if let Some(anchor) = self.drag_anchor_local {
            if !self.is_dragging_marquee
                && should_enter_drag_select(
                    f32::from(anchor.x),
                    f32::from(anchor.y),
                    f32::from(ev.position.x),
                    f32::from(ev.position.y),
                )
            {
                self.is_dragging_marquee = true;
            }
        }

        if !self.is_dragging_marquee {
            let now = Instant::now();
            let should_emit = self.last_hover_emit_at.is_none_or(|prev| {
                now.duration_since(prev) >= Duration::from_millis(HOVER_EMIT_THROTTLE_MS)
            });
            if should_emit {
                self.last_hover_emit_at = Some(now);
                let (screen_x, screen_y) = self.local_to_global(ev.position);
                let _ = self.action_tx.send(PointAndChatAction::HoverMoved {
                    display_index: self.display.display_index,
                    screen_x,
                    screen_y,
                });
            }
        }
        cx.notify();
    }

    fn handle_left_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dismissed {
            return;
        }
        window.focus(&self.focus_handle);
        self.cursor_local = Some(ev.position);
        self.drag_anchor_local = Some(ev.position);
        self.is_dragging_marquee = false;
        cx.notify();
    }

    fn handle_left_mouse_up(&mut self, ev: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.dismissed {
            return;
        }
        self.cursor_local = Some(ev.position);
        let anchor = self.drag_anchor_local.take();
        let was_dragging = self.is_dragging_marquee;
        self.is_dragging_marquee = false;

        let (end_x, end_y) = self.local_to_global(ev.position);
        if let Some(start) = anchor {
            let (start_x, start_y) = self.local_to_global(start);
            if was_dragging || should_enter_drag_select(start_x, start_y, end_x, end_y) {
                let rect = ScreenRect::from_two_points(start_x, start_y, end_x, end_y)
                    .clamp_to(self.display.bounds);
                if rect.width >= DRAG_THRESHOLD_PX && rect.height >= DRAG_THRESHOLD_PX {
                    self.dismissed = true;
                    let _ = self.action_tx.send(PointAndChatAction::SelectMarquee {
                        display_index: self.display.display_index,
                        rect,
                    });
                    cx.notify();
                    return;
                }
            }
        }

        self.dismissed = true;
        let _ = self.action_tx.send(PointAndChatAction::SelectClick {
            display_index: self.display.display_index,
            screen_x: end_x,
            screen_y: end_y,
        });
        cx.notify();
    }

    fn handle_scroll_wheel(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) {
        if self.dismissed || self.is_dragging_marquee {
            return;
        }
        let dy = match ev.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 18.0,
        };
        if dy.abs() < 0.05 {
            return;
        }
        self.scroll_accumulator += dy;
        if self.scroll_accumulator.abs() < SCROLL_STEP_THRESHOLD {
            return;
        }
        let now = Instant::now();
        if self.last_scroll_step_at.is_some_and(|prev| {
            now.duration_since(prev) < Duration::from_millis(SCROLL_STEP_COOLDOWN_MS)
        }) {
            return;
        }
        let delta = if self.scroll_accumulator > 0.0 { 1 } else { -1 };
        self.scroll_accumulator = 0.0;
        self.last_scroll_step_at = Some(now);
        let _ = self.action_tx.send(PointAndChatAction::HierarchyStep { delta });
        cx.notify();
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.dismissed {
            return;
        }
        let key = ev.keystroke.key.as_str();
        if key.eq_ignore_ascii_case("escape") {
            cx.stop_propagation();
            if self.is_dragging_marquee {
                self.drag_anchor_local = None;
                self.is_dragging_marquee = false;
                cx.notify();
            } else {
                self.emit_cancel(cx);
            }
        } else if key.eq_ignore_ascii_case("up") || key.eq_ignore_ascii_case("arrowup") {
            cx.stop_propagation();
            let _ = self.action_tx.send(PointAndChatAction::HierarchyStep { delta: 1 });
        } else if key.eq_ignore_ascii_case("down") || key.eq_ignore_ascii_case("arrowdown") {
            cx.stop_propagation();
            let _ = self.action_tx.send(PointAndChatAction::HierarchyStep { delta: -1 });
        }
    }

    fn render_hover_highlight(
        &self,
        hl: &ActiveHoverHighlight,
        lang: &str,
        dw: f32,
        dh: f32,
    ) -> Option<AnyElement> {
        let local = ScreenRect::new(
            hl.bounds.x - self.display.bounds.x,
            hl.bounds.y - self.display.bounds.y,
            hl.bounds.width,
            hl.bounds.height,
        )
        .clamp_to(ScreenRect::new(0.0, 0.0, dw, dh));
        if local.width < 4.0 || local.height < 4.0 {
            return None;
        }

        let pill_x = local.x.clamp(8.0, (dw - LABEL_PILL_EST_MAX_W - 8.0).max(8.0));
        let pill_y = if local.y >= 62.0 {
            local.y - 30.0
        } else if local.bottom() + 34.0 <= dh {
            local.bottom() + 6.0
        } else {
            (local.y + 8.0).clamp(54.0, (dh - 34.0).max(8.0))
        };

        let hierarchy_badge = if hl.total_levels > 1 {
            if hl.level_1based > 1 {
                let txt = if lang.starts_with("zh") {
                    format!("层级 {}/{} · 滚轮", hl.level_1based, hl.total_levels)
                } else {
                    format!("Level {}/{} · Scroll", hl.level_1based, hl.total_levels)
                };
                Some((true, txt))
            } else {
                Some((false, tr_str(lang, "滚轮扩选", "Scroll to expand").to_string()))
            }
        } else {
            None
        };

        let shadow = vec![BoxShadow {
            color: hsla(0.0, 0.0, 0.0, 0.34),
            offset: point(px(0.0), px(4.0)),
            blur_radius: px(12.0),
            spread_radius: px(0.0),
        }];

        Some(
            div()
                .absolute().inset_0()
                .child(
                    div()
                        .absolute().left(px(local.x)).top(px(local.y))
                        .w(px(local.width)).h(px(local.height))
                        .rounded(px(6.0)).border_2().border_color(rgb(ACCENT_BLUE_HEX))
                        .bg(rgba(0x0A84FF1C)),
                )
                .child(
                    div()
                        .absolute().left(px(pill_x)).top(px(pill_y))
                        .max_w(px(LABEL_PILL_EST_MAX_W)).px(px(9.0)).py(px(4.0))
                        .rounded(px(8.0)).bg(rgba(0x10131AE8))
                        .border_1().border_color(rgba(0x0A84FFAA)).shadow(shadow)
                        .flex().items_center().gap(px(5.0))
                        .child(div().w(px(6.0)).h(px(6.0)).flex_shrink_0().rounded_full().bg(rgb(ACCENT_BLUE_HEX)))
                        .child(div().flex_shrink_0().text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xF8FAFC)).child(hl.app_name.clone()))
                        .when(!hl.snippet.is_empty(), |row| {
                            row.child(div().flex_shrink_0().text_size(px(11.0)).text_color(rgba(0x94A3B8CC)).child("·"))
                                .child(div().truncate().text_size(px(11.0)).text_color(rgb(0xCBD5E1)).child(hl.snippet.clone()))
                        })
                        .when_some(hierarchy_badge, |row, (stepped, txt)| {
                            row.child(
                                div()
                                    .flex_shrink_0().ml(px(2.0)).px(px(5.0)).py(px(1.0)).rounded(px(5.0))
                                    .bg(if stepped { rgba(0x0A84FF3B) } else { rgba(0xFFFFFF14) })
                                    .text_size(px(9.5)).font_weight(FontWeight::MEDIUM)
                                    .text_color(if stepped { rgb(0x93C5FD) } else { rgb(0x94A3B8) })
                                    .child(txt),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_drag_marquee(&self, sel: ScreenRect, dw: f32, dh: f32) -> AnyElement {
        let scrim = rgba(0x0000003D);
        let right_w = (dw - sel.right()).max(0.0);
        let bottom_h = (dh - sel.bottom()).max(0.0);
        let dims_label = format!(
            "{} × {}",
            sel.width.round().max(1.0) as u32,
            sel.height.round().max(1.0) as u32
        );
        let dims_x = if sel.right() - DIMS_PILL_EST_W >= 8.0 {
            (sel.right() - DIMS_PILL_EST_W).clamp(8.0, (dw - DIMS_PILL_EST_W - 8.0).max(8.0))
        } else {
            sel.x.clamp(8.0, (dw - DIMS_PILL_EST_W - 8.0).max(8.0))
        };
        let dims_y = if sel.bottom() + DIMS_PILL_EST_H + 8.0 <= dh {
            sel.bottom() + 6.0
        } else {
            (sel.bottom() - DIMS_PILL_EST_H - 6.0).max(8.0)
        };
        let corner = |cx: f32, cy: f32| {
            div()
                .absolute().left(px(cx - 3.0)).top(px(cy - 3.0))
                .w(px(6.0)).h(px(6.0)).rounded(px(2.0))
                .bg(rgb(0xFFFFFF)).border_1().border_color(rgb(ACCENT_BLUE_HEX))
        };

        div()
            .absolute().inset_0()
            .child(div().absolute().left(px(0.0)).top(px(0.0)).w(px(dw)).h(px(sel.y.max(0.0))).bg(scrim))
            .child(div().absolute().left(px(0.0)).top(px(sel.bottom())).w(px(dw)).h(px(bottom_h)).bg(scrim))
            .child(div().absolute().left(px(0.0)).top(px(sel.y)).w(px(sel.x.max(0.0))).h(px(sel.height)).bg(scrim))
            .child(div().absolute().left(px(sel.right())).top(px(sel.y)).w(px(right_w)).h(px(sel.height)).bg(scrim))
            .child(
                div()
                    .absolute().left(px(sel.x)).top(px(sel.y)).w(px(sel.width)).h(px(sel.height))
                    .rounded(px(4.0)).border_2().border_color(rgb(ACCENT_BLUE_HEX)).bg(rgba(0x0A84FF0C)),
            )
            .child(corner(sel.x, sel.y))
            .child(corner(sel.right(), sel.y))
            .child(corner(sel.x, sel.bottom()))
            .child(corner(sel.right(), sel.bottom()))
            .child(
                div()
                    .absolute().left(px(dims_x)).top(px(dims_y))
                    .px(px(7.0)).py(px(3.0)).rounded(px(6.0))
                    .bg(rgba(0x10131AE6)).border_1().border_color(rgba(0xFFFFFF29))
                    .text_size(px(10.5)).font_weight(FontWeight::MEDIUM).text_color(rgb(0xF8FAFC))
                    .child(dims_label),
            )
            .into_any_element()
    }

    fn render_top_hint_bar(&self, lang: &str, ax_granted: bool) -> AnyElement {
        let hint_text = tr_str(
            lang,
            "点击元素或框选区域 · 滚轮调整范围 · Esc 取消",
            "Click element or drag region · Scroll to expand · Esc to cancel",
        );
        let shadow = vec![BoxShadow {
            color: hsla(0.0, 0.0, 0.0, 0.30),
            offset: point(px(0.0), px(4.0)),
            blur_radius: px(14.0),
            spread_radius: px(0.0),
        }];
        div()
            .absolute().top(px(16.0)).left(px(0.0)).right(px(0.0)).flex().justify_center()
            .child(
                div()
                    .px(px(13.0)).py(px(6.0)).rounded_full()
                    .bg(rgba(0x10131AD9)).border_1().border_color(rgba(0xFFFFFF24)).shadow(shadow)
                    .flex().items_center().gap(px(7.0))
                    .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(rgb(ACCENT_BLUE_HEX)))
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xF8FAFC)).child("Fabushi"))
                    .child(div().text_size(px(11.0)).text_color(rgb(0xCBD5E1)).child(hint_text))
                    .when(!ax_granted && cfg!(target_os = "macos"), |bar| {
                        bar.child(
                            div()
                                .px(px(6.0)).py(px(1.5)).rounded_full().bg(rgba(0xF59E0B2E))
                                .text_size(px(10.0)).font_weight(FontWeight::MEDIUM).text_color(rgb(0xFDE68A))
                                .child(tr_str(lang, "框选可用", "Drag ready")),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_cursor_pill(&self, cursor: Point<Pixels>, dw: f32, dh: f32) -> AnyElement {
        let cx = f32::from(cursor.x);
        let cy = f32::from(cursor.y);
        let pill_x = if cx + 16.0 + CURSOR_PILL_EST_W <= dw - 8.0 {
            cx + 16.0
        } else {
            (cx - CURSOR_PILL_EST_W - 12.0).max(8.0)
        };
        let pill_y = if cy + 18.0 + CURSOR_PILL_EST_H <= dh - 8.0 {
            cy + 18.0
        } else {
            (cy - CURSOR_PILL_EST_H - 12.0).max(8.0)
        };
        let shadow = vec![BoxShadow {
            color: hsla(0.0, 0.0, 0.0, 0.32),
            offset: point(px(0.0), px(3.0)),
            blur_radius: px(10.0),
            spread_radius: px(0.0),
        }];
        div()
            .absolute().left(px(pill_x)).top(px(pill_y))
            .px(px(9.0)).py(px(4.0)).rounded_full()
            .bg(rgba(0x10131AE6)).border_1().border_color(rgba(0xFFFFFF29)).shadow(shadow)
            .flex().items_center().gap(px(5.0))
            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(rgb(ACCENT_BLUE_HEX)))
            .child(div().text_size(px(11.0)).font_weight(FontWeight::MEDIUM).text_color(rgb(0xF8FAFC)).child("Fabushi"))
            .into_any_element()
    }
}

impl Focusable for PointOverlayView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PointOverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.did_initial_focus {
            self.did_initial_focus = true;
            window.focus(&self.focus_handle);
        }

        let vp = window.viewport_size();
        let dw = f32::from(vp.width).max(self.display.bounds.width).max(1.0);
        let dh = f32::from(vp.height).max(self.display.bounds.height).max(1.0);

        let (lang, ax_granted, hover_hl) = {
            let guard = self.shared.read();
            let lang = if guard.is_zh { "zh-CN" } else { "en" };
            let hl = guard.active_hover_highlight().filter(|h| {
                h.display_index == self.display.display_index
                    || (h.bounds.x < self.display.bounds.right()
                        && h.bounds.right() > self.display.bounds.x
                        && h.bounds.y < self.display.bounds.bottom()
                        && h.bounds.bottom() > self.display.bounds.y)
            });
            (lang, guard.accessibility_granted, hl)
        };

        let marquee_layer = self.active_marquee_local().map(|sel| self.render_drag_marquee(sel, dw, dh));
        let hover_layer = if marquee_layer.is_none() {
            hover_hl.as_ref().and_then(|hl| self.render_hover_highlight(hl, lang, dw, dh))
        } else {
            None
        };
        let cursor_pill = self.cursor_local.map(|pos| self.render_cursor_pill(pos, dw, dh));

        div()
            .id(("point-overlay-root", self.display.display_index))
            .track_focus(&self.focus_handle)
            .size_full().relative().overflow_hidden().cursor_crosshair()
            // Alpha 1/255 is visually imperceptible while guaranteeing hit-testing across all OSes
            .bg(rgba(0x00000001))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && !this.is_dragging_marquee && this.cursor_local.is_some() {
                    this.cursor_local = None;
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                this.handle_mouse_move(ev, window, cx);
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.handle_left_mouse_down(ev, window, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                this.handle_left_mouse_up(ev, cx);
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| {
                this.emit_cancel(cx);
            }))
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                this.handle_scroll_wheel(ev, cx);
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                this.handle_key_down(ev, cx);
            }))
            .when_some(hover_layer, |root, layer| root.child(layer))
            .when_some(marquee_layer, |root, layer| root.child(layer))
            .child(self.render_top_hint_bar(lang, ax_granted))
            .when_some(cursor_pill, |root, pill| root.child(pill))
    }
}
