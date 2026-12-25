//! Unified desktop text input display, blinking caret scheduler, and pixel-exact
//! IME candidate anchor registry shared across all GPUI inputs and search boxes.
//!
//! Solves three systemic desktop input issues:
//! 1. **Exact IME candidate positioning**: every focused caret/preedit paints and registers its
//!    exact window-space `Bounds<Pixels>` under its [`ImeAnchorKey`], so macOS
//!    `firstRectForCharacterRange:` / X11 / Wayland / Windows IME candidate popups always anchor
//!    directly at the active input (never floating to the top of the screen).
//! 2. **Native blinking carets everywhere**: lock-free activity clock + crash-safe GPUI 0.2.2
//!    `(AnyWindowHandle, EntityId)` delayed notifier (`530ms` on / `530ms` off, solid immediately
//!    on keystrokes/focus/IME composition, zero CPU when window is inactive).
//! 3. **Unified search & field UX**: consistent single-line auto-scrolling text shaping (caret
//!    always visible even in narrow search pills, caret before placeholder when empty, subtle
//!    baseline-underlined IME preedit, I-beam pointer cursor, consistent focus colors).

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::{
    AlignSelf, AnyElement, AnyWindowHandle, App, AppContext, AsyncApp, Bounds, ContentMask,
    CursorStyle, DispatchPhase, Element, ElementId, EntityId, GlobalElementId, HighlightStyle,
    Hitbox, HitboxBehavior, Hsla, InspectorElementId, InteractiveElement, IntoElement, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Rgba,
    ScrollDelta, ScrollHandle, ScrollWheelEvent, SharedString, Size, StatefulInteractiveElement,
    Style, Styled, StyledText, TextRun, UnderlineStyle, Window, div, fill, point, px, rgb, size,
};
use parking_lot::Mutex;

use crate::components::ui::unified_text_edit::{
    closest_utf8_index_for_x, compute_single_line_caret_scroll, display_byte_to_raw_byte,
    raw_byte_to_display_byte, unified_input_begin_mouse_selection,
    unified_input_finish_mouse_selection, unified_input_is_dragging, unified_input_snapshot,
    unified_input_update_mouse_selection, unified_input_update_scroll_x,
    unified_input_wheel_scroll_x,
};
use crate::theme::TdesktopThemePalette;
use crate::views::composer::editor_state::clamp_char_boundary;
use crate::views::stage::selectable_text::closest_byte_offset_for_position;

/// Standard native macOS / desktop caret blink half-period (`530ms` ON, `530ms` OFF).
pub const CARET_BLINK_HALF_PERIOD_MS: u64 = 530;

/// Full blink cycle period (`1060ms`).
pub const CARET_BLINK_CYCLE_MS: u64 = CARET_BLINK_HALF_PERIOD_MS * 2;

/// Idle duration after which a focused caret freezes steadily visible (solid ON) with 0 Hz
/// timer wakeups until the next typing, click, selection, or focus event calls
/// [`notify_caret_activity`].
pub const CARET_BLINK_IDLE_FREEZE_MS: u64 = 12_000;

/// Minimum delay between scheduled blink notifications to guard against hot loops.
const MIN_BLINK_TIMER_DELAY_MS: u64 = 16;

/// Canonical logical owner key for painted IME caret/preedit window-space anchors.
///
/// Keying anchors by `(AnyWindowHandle, ImeAnchorKey)` guarantees overlays, search popovers,
/// settings search, and the chat composer never clobber one another's IME candidate position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImeAnchorKey {
    Composer,
    SettingsNavSearch,
    SettingsField,
    SidebarSearch,
    StageSearch,
    StageModelPickerSearch,
    StageSideChatsSearch,
    GlobalSearchModal,
    ChannelCreateModal,
    CommandPalette,
    PointAndChat,
    AuthWizard,
    SidePanelSearch,
    SidePanelEditor,
    ModalDialog,
    CreationModal,
    ContactsModal,
    PasscodeLock,
    AppleCompose,
    InspectorBot,
    BotAssistCard,
    BrowserInput,
    CommunityInput,
    ContentHubInput,
    OpenBotInput,
    OrcaInput,
    StudioInput,
    TerminalInput,
    Generic,
}

#[derive(Debug, Clone, Copy)]
pub struct PaintedImeAnchor {
    pub caret_bounds: Bounds<Pixels>,
    pub preedit_bounds: Option<Bounds<Pixels>>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CaretBlinkTick {
    generation: u64,
    fire_at_ms: u64,
}

static CARET_CLOCK_EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_CARET_ACTIVITY_MS: AtomicU64 = AtomicU64::new(0);
static NEXT_BLINK_TICK_GEN: AtomicU64 = AtomicU64::new(1);
static PENDING_BLINK_TICKS: OnceLock<Mutex<HashMap<(AnyWindowHandle, EntityId), CaretBlinkTick>>> =
    OnceLock::new();
static IME_ANCHOR_REGISTRY: OnceLock<
    Mutex<HashMap<(AnyWindowHandle, ImeAnchorKey), PaintedImeAnchor>>,
> = OnceLock::new();
static IME_LATEST_KEY_PER_WINDOW: OnceLock<Mutex<HashMap<AnyWindowHandle, ImeAnchorKey>>> =
    OnceLock::new();
static ACTIVE_SHELL_IME_PREEDIT: OnceLock<Mutex<Option<(ImeAnchorKey, String)>>> = OnceLock::new();

/// Publishes the shell's active IME preedit for `key` so any focused input box rendering under
/// that key automatically displays underlined CJK preedit without extra plumbing.
pub fn set_active_shell_ime_preedit(key: ImeAnchorKey, preedit: Option<&str>) {
    let slot = ACTIVE_SHELL_IME_PREEDIT.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock();
    *guard = preedit
        .filter(|s| !s.is_empty())
        .map(|s| (key, s.to_string()));
}

/// Clears any mirrored active shell IME preedit.
pub fn clear_active_shell_ime_preedit() {
    if let Some(slot) = ACTIVE_SHELL_IME_PREEDIT.get() {
        *slot.lock() = None;
    }
}

/// Returns the mirrored active shell IME preedit if it matches `key`.
pub fn active_shell_ime_preedit_for(key: ImeAnchorKey) -> Option<String> {
    let slot = ACTIVE_SHELL_IME_PREEDIT.get()?;
    let guard = slot.lock();
    let (active_key, text) = guard.as_ref()?;
    if *active_key == key || key == ImeAnchorKey::Generic {
        Some(text.clone())
    } else {
        None
    }
}

#[inline]
pub fn caret_monotonic_ms() -> u64 {
    let epoch = CARET_CLOCK_EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_millis() as u64
}

/// Resets the global caret blink phase to solid-ON immediately on typing, cursor movement,
/// mouse focus, or IME composition updates so the caret never flickers out during active input.
#[inline]
pub fn notify_caret_activity() {
    LAST_CARET_ACTIVITY_MS.store(caret_monotonic_ms(), Ordering::Relaxed);
}

/// Pure blink phase evaluator returning `(is_caret_visible, ms_until_next_toggle)`.
///
/// Once idle for at least [`CARET_BLINK_IDLE_FREEZE_MS`], returns `(true, 0)` so the caret
/// remains steadily visible with 0 Hz wakeups until the next user activity.
#[inline]
pub fn compute_caret_blink_phase(now_ms: u64, last_activity_ms: u64) -> (bool, u64) {
    if now_ms <= last_activity_ms {
        return (true, CARET_BLINK_HALF_PERIOD_MS);
    }
    let elapsed = now_ms - last_activity_ms;
    if elapsed >= CARET_BLINK_IDLE_FREEZE_MS {
        return (true, 0);
    }
    let cycle_pos = elapsed % CARET_BLINK_CYCLE_MS;
    if cycle_pos < CARET_BLINK_HALF_PERIOD_MS {
        let remaining = (CARET_BLINK_HALF_PERIOD_MS - cycle_pos)
            .clamp(MIN_BLINK_TIMER_DELAY_MS, CARET_BLINK_HALF_PERIOD_MS);
        (true, remaining)
    } else {
        let remaining = (CARET_BLINK_CYCLE_MS - cycle_pos)
            .clamp(MIN_BLINK_TIMER_DELAY_MS, CARET_BLINK_HALF_PERIOD_MS);
        (false, remaining)
    }
}

fn register_caret_blink_tick<K: Eq + std::hash::Hash>(
    ticks: &mut HashMap<K, CaretBlinkTick>,
    key: K,
    now_ms: u64,
    fire_at_ms: u64,
) -> Option<u64> {
    if let Some(existing) = ticks.get(&key) {
        // Keep a still-future earliest wake-up; replace stale/past entries so blinking never stalls.
        if existing.fire_at_ms > now_ms && existing.fire_at_ms <= fire_at_ms {
            return None;
        }
    }
    let generation = NEXT_BLINK_TICK_GEN.fetch_add(1, Ordering::Relaxed);
    ticks.insert(
        key,
        CaretBlinkTick {
            generation,
            fire_at_ms,
        },
    );
    Some(generation)
}

fn consume_caret_blink_tick<K: Eq + std::hash::Hash>(
    ticks: &mut HashMap<K, CaretBlinkTick>,
    key: &K,
    generation: u64,
) -> bool {
    match ticks.get(key) {
        Some(existing) if existing.generation == generation => {
            ticks.remove(key);
            true
        }
        _ => false,
    }
}

/// Evaluates whether a focused caret should be painted on the current frame and schedules
/// a single deduplicated wake-up notification for the current view at the next blink edge.
///
/// Uses `window.current_view()` captured synchronously during `paint` and notifies that
/// `EntityId` inside `app.update_window(...)` — never calling `Window::request_animation_frame()`
/// asynchronously (which panics outside `Window::draw()` in GPUI 0.2.2).
pub fn evaluate_and_schedule_caret_blink(
    window: &Window,
    cx: &mut App,
    force_visible: bool,
) -> bool {
    if !window.is_window_active() {
        return false;
    }
    if force_visible {
        return true;
    }
    let now_ms = caret_monotonic_ms();
    let last_ms = LAST_CARET_ACTIVITY_MS.load(Ordering::Relaxed);
    let (visible, delay_ms) = compute_caret_blink_phase(now_ms, last_ms);
    if delay_ms == 0 {
        return visible;
    }
    let win_handle = window.window_handle();
    let view_id = window.current_view();
    let key = (win_handle, view_id);
    let fire_at_ms = now_ms.saturating_add(delay_ms);
    let scheduled = PENDING_BLINK_TICKS.get_or_init(|| Mutex::new(HashMap::new()));
    let Some(generation) = register_caret_blink_tick(&mut scheduled.lock(), key, now_ms, fire_at_ms) else {
        return visible;
    };
    cx.spawn(async move |app: &mut AsyncApp| {
        app.background_executor()
            .timer(Duration::from_millis(delay_ms))
            .await;
        let should_fire = PENDING_BLINK_TICKS
            .get()
            .map(|map| consume_caret_blink_tick(&mut map.lock(), &key, generation))
            .unwrap_or(false);
        if !should_fire {
            return;
        }
        let _ = app.update_window(win_handle, |_, win, cx| {
            if win.is_window_active() {
                cx.notify(view_id);
            }
        });
    })
    .detach();
    visible
}

/// Records the exact window-space painted caret bounds (and optional IME preedit bounds)
/// for the given window and logical [`ImeAnchorKey`].
pub fn record_ime_caret_anchor(
    window: &Window,
    key: ImeAnchorKey,
    caret_bounds: Bounds<Pixels>,
    preedit_bounds: Option<Bounds<Pixels>>,
) {
    let win_handle = window.window_handle();
    let anchor = PaintedImeAnchor {
        caret_bounds,
        preedit_bounds,
        updated_at_ms: caret_monotonic_ms(),
    };
    let registry = IME_ANCHOR_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    registry.lock().insert((win_handle, key), anchor);
    let latest = IME_LATEST_KEY_PER_WINDOW.get_or_init(|| Mutex::new(HashMap::new()));
    latest.lock().insert(win_handle, key);
}

/// Records only `preedit_bounds` for an anchor key while preserving any existing `caret_bounds`.
pub fn record_ime_preedit_anchor(
    window: &Window,
    key: ImeAnchorKey,
    preedit_bounds: Bounds<Pixels>,
) {
    let win_handle = window.window_handle();
    let now_ms = caret_monotonic_ms();
    let registry = IME_ANCHOR_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = registry.lock();
    map.entry((win_handle, key))
        .and_modify(|entry| {
            entry.preedit_bounds = Some(preedit_bounds);
            entry.updated_at_ms = now_ms;
        })
        .or_insert(PaintedImeAnchor {
            caret_bounds: Bounds::new(
                point(preedit_bounds.right(), preedit_bounds.top()),
                size(px(2.0), preedit_bounds.size.height.max(px(18.0))),
            ),
            preedit_bounds: Some(preedit_bounds),
            updated_at_ms: now_ms,
        });
    let latest = IME_LATEST_KEY_PER_WINDOW.get_or_init(|| Mutex::new(HashMap::new()));
    latest.lock().insert(win_handle, key);
}

/// Clamps an IME bounds rect strictly inside the window viewport with sane positive dimensions
/// so macOS/X11/Wayland/Windows candidate bars can never jump to negative or off-screen positions.
pub fn clamp_ime_bounds_to_viewport(
    bounds: Bounds<Pixels>,
    viewport: Size<Pixels>,
) -> Bounds<Pixels> {
    let vp_w = f32::from(viewport.width);
    let vp_h = f32::from(viewport.height);
    let w = f32::from(bounds.size.width).clamp(2.0, (vp_w - 16.0).max(2.0));
    let h = f32::from(bounds.size.height).clamp(16.0, 48.0);
    let mut x = f32::from(bounds.origin.x);
    let mut y = f32::from(bounds.origin.y);
    if !x.is_finite() {
        x = 16.0;
    }
    if !y.is_finite() {
        y = 16.0;
    }
    if vp_w > 32.0 {
        x = x.clamp(8.0, (vp_w - w - 8.0).max(8.0));
    } else {
        x = x.max(0.0);
    }
    if vp_h > 32.0 {
        y = y.clamp(8.0, (vp_h - h - 8.0).max(8.0));
    } else {
        y = y.max(0.0);
    }
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

/// Resolves the best window-space IME rect for `key`: prefers the exact painted `preedit_bounds`
/// when actively composing (`prefer_preedit`), then the exact painted `caret_bounds`, then falls
/// back to `fallback_bounds` — always clamped strictly inside `window.viewport_size()`.
pub fn resolve_ime_bounds_for_window(
    window: &Window,
    key: ImeAnchorKey,
    prefer_preedit: bool,
    fallback_bounds: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let win_handle = window.window_handle();
    let uses_generic_helper = matches!(
        key,
        ImeAnchorKey::SettingsField
            | ImeAnchorKey::InspectorBot
            | ImeAnchorKey::TerminalInput
            | ImeAnchorKey::Generic
    );
    let painted = IME_ANCHOR_REGISTRY.get().and_then(|reg| {
        let map = reg.lock();
        let direct = map.get(&(win_handle, key)).copied();
        if !uses_generic_helper {
            return direct;
        }
        let generic = map.get(&(win_handle, ImeAnchorKey::Generic)).copied();
        match (direct, generic) {
            (Some(d), Some(g)) if g.updated_at_ms > d.updated_at_ms => Some(g),
            (Some(d), _) => Some(d),
            (None, Some(g)) => Some(g),
            (None, None) => {
                if key == ImeAnchorKey::Generic {
                    IME_LATEST_KEY_PER_WINDOW
                        .get()
                        .and_then(|l| l.lock().get(&win_handle).copied())
                        .and_then(|latest_k| map.get(&(win_handle, latest_k)).copied())
                } else {
                    None
                }
            }
        }
    });
    let chosen = match painted {
        Some(anchor) => {
            if prefer_preedit {
                anchor.preedit_bounds.unwrap_or(anchor.caret_bounds)
            } else {
                anchor.caret_bounds
            }
        }
        None => fallback_bounds,
    };
    clamp_ime_bounds_to_viewport(chosen, window.viewport_size())
}

/// Computes effective container bounds for an `EntityInputHandler::bounds_for_range` fallback
/// when `element_bounds` is zero-sized (e.g., before layout or in unit tests).
pub fn effective_ime_container_bounds(
    element_bounds: Bounds<Pixels>,
    window: &Window,
) -> Bounds<Pixels> {
    let vp = window.viewport_size();
    let w = f32::from(element_bounds.size.width);
    let h = f32::from(element_bounds.size.height);
    if w >= 40.0 && h >= 40.0 {
        element_bounds
    } else {
        let fallback_w = if f32::from(vp.width) >= 40.0 {
            vp.width
        } else {
            px(1200.0)
        };
        let fallback_h = if f32::from(vp.height) >= 40.0 {
            vp.height
        } else {
            px(800.0)
        };
        Bounds::new(point(px(0.0), px(0.0)), size(fallback_w, fallback_h))
    }
}

/// Consistent theme-derived colors for all desktop text inputs and search boxes.
#[derive(Debug, Clone, Copy)]
pub struct UnifiedInputColors {
    pub text: Rgba,
    pub placeholder: Rgba,
    pub caret: Rgba,
    pub preedit_text: Rgba,
    pub preedit_underline: Rgba,
    pub selection_bg: Rgba,
    pub focus_border: Rgba,
    pub idle_border: Rgba,
}

pub fn unified_input_colors(palette: &TdesktopThemePalette) -> UnifiedInputColors {
    if palette.is_apple_style() {
        let ob = palette.openbot_palette();
        UnifiedInputColors {
            text: ob.text_primary(),
            placeholder: ob.text_dim(),
            caret: ob.text_primary(),
            preedit_text: ob.text_secondary(),
            preedit_underline: ob.text_primary(),
            selection_bg: ob.accent_soft(),
            focus_border: ob.text_muted(),
            idle_border: ob.border_hairline(),
        }
    } else {
        UnifiedInputColors {
            text: rgb(palette.text_primary).into(),
            placeholder: rgb(palette.text_secondary).into(),
            caret: rgb(palette.accent).into(),
            preedit_text: rgb(palette.accent).into(),
            preedit_underline: rgb(palette.accent).into(),
            selection_bg: TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.30),
            focus_border: rgb(palette.accent).into(),
            idle_border: rgb(palette.border_fg).into(),
        }
    }
}

/// Sanitizes text for GPUI's single-line `shape_line` (which debug-asserts no `\n` characters).
pub fn sanitize_single_line_text(raw: &str) -> String {
    if !raw.contains(['\n', '\r']) {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                out.push(' ');
            }
            '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// Custom GPUI element rendering a native blinking vertical caret (`1.5px` wide, rounded caps)
/// that always records its painted window-space bounds into [`IME_ANCHOR_REGISTRY`].
pub struct BlinkingCaretElement {
    height: Pixels,
    color: Rgba,
    anchor_key: ImeAnchorKey,
    force_visible: bool,
    preserve_preedit: bool,
}

/// Creates a native blinking caret element with exact IME anchor tracking.
pub fn blinking_caret(
    height: Pixels,
    color: Rgba,
    anchor_key: ImeAnchorKey,
    force_visible: bool,
) -> AnyElement {
    BlinkingCaretElement {
        height,
        color,
        anchor_key,
        force_visible,
        preserve_preedit: false,
    }
    .into_any_element()
}

/// Creates a native blinking caret element that preserves a companion preedit anchor painted in
/// the same frame.
pub fn blinking_caret_preserving_preedit(
    height: Pixels,
    color: Rgba,
    anchor_key: ImeAnchorKey,
    force_visible: bool,
) -> AnyElement {
    BlinkingCaretElement {
        height,
        color,
        anchor_key,
        force_visible,
        preserve_preedit: true,
    }
    .into_any_element()
}

impl Element for BlinkingCaretElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = px(2.0).into();
        style.size.height = self.height.into();
        style.flex_shrink = 0.0;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let caret_h = if bounds.size.height > px(0.0) {
            bounds.size.height
        } else {
            self.height
        };
        let anchor_h = caret_h.max(px(16.0));
        let caret_anchor = Bounds::new(bounds.origin, size(px(2.0), anchor_h));
        if self.preserve_preedit {
            let existing_preedit = IME_ANCHOR_REGISTRY
                .get()
                .and_then(|r| {
                    r.lock()
                        .get(&(window.window_handle(), self.anchor_key))
                        .copied()
                })
                .and_then(|a| a.preedit_bounds);
            record_ime_caret_anchor(window, self.anchor_key, caret_anchor, existing_preedit);
        } else {
            record_ime_caret_anchor(window, self.anchor_key, caret_anchor, None);
        }

        if evaluate_and_schedule_caret_blink(window, cx, self.force_visible) {
            window.paint_quad(
                fill(
                    Bounds::new(bounds.origin, size(px(2.0), caret_h)),
                    self.color,
                )
                .corner_radii(px(1.0)),
            );
        }
    }
}

impl IntoElement for BlinkingCaretElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Configuration for [`render_single_line_input_text`].
#[derive(Clone)]
pub struct SingleLineInputProps<'a> {
    pub text: &'a str,
    pub preedit: Option<&'a str>,
    pub placeholder: &'a str,
    pub focused: bool,
    pub masked: bool,
    pub selected_all: bool,
    pub font_size_px: f32,
    pub text_color: Rgba,
    pub placeholder_color: Rgba,
    pub caret_color: Rgba,
    pub preedit_color: Rgba,
    pub preedit_underline_color: Rgba,
    pub selection_bg: Rgba,
    pub anchor_key: ImeAnchorKey,
}

/// Custom single-line input text element featuring:
/// - Native shaped text via GPUI `TextSystem::shape_line`
/// - Exact cursor placement, partial/full range selection highlight, and inline mid-text IME preedit
/// - Built-in mouse click-to-caret, Shift+click, double-click word, triple-click select-all, and
///   window-level mouse drag selection (including edge auto-scroll on overflow)
/// - Caret-following horizontal scrolling + mouse-wheel / trackpad horizontal scrolling
/// - Pixel-exact window-space IME caret & preedit anchor registration
/// - Native 530ms blinking caret + I-beam cursor
struct SingleLineInputElement {
    raw_text: String,
    masked: bool,
    preedit: String,
    placeholder: String,
    focused: bool,
    selected_all: bool,
    centered: bool,
    font_size_px: f32,
    text_color: Rgba,
    placeholder_color: Rgba,
    caret_color: Rgba,
    preedit_color: Rgba,
    preedit_underline_color: Rgba,
    selection_bg: Rgba,
    anchor_key: ImeAnchorKey,
}

/// Computes `(caret_x, placeholder_x)` for an empty single-line text input.
/// When `centered` is `true`, centers the placeholder (and leading caret if focused)
/// within `[bounds_left, bounds_left + bounds_width]`, clamping to `bounds_left` on overflow.
pub fn compute_empty_single_line_positions(
    bounds_left: f32,
    bounds_width: f32,
    placeholder_width: f32,
    focused: bool,
    centered: bool,
) -> (f32, f32) {
    let caret_gap = if focused && placeholder_width > 0.0 {
        3.5
    } else {
        0.0
    };
    if !centered {
        return (
            bounds_left,
            bounds_left + if focused { 3.5 } else { 0.0 },
        );
    }
    let total_w = placeholder_width.max(0.0) + caret_gap;
    let start_x = bounds_left + ((bounds_width - total_w) * 0.5).max(0.0);
    (start_x, start_x + caret_gap)
}

/// Computes `(text_origin_x, scroll_x)` for a non-empty single-line text input.
/// When `centered` is `true` and the shaped text fits inside `bounds_width`, centers
/// the text horizontally; once the text overflows `bounds_width`, falls back smoothly
/// to standard left-aligned / focused tail-scrolling behavior.
pub fn compute_single_line_horizontal_layout(
    bounds_left: f32,
    bounds_width: f32,
    text_width: f32,
    focused: bool,
    centered: bool,
) -> (f32, f32) {
    let max_vis_w = bounds_width.max(1.0);
    if centered && text_width + 3.0 <= max_vis_w {
        let align_x = (max_vis_w - text_width) * 0.5;
        return (bounds_left + align_x, 0.0);
    }
    let scroll_x = if focused && text_width + 3.0 > max_vis_w {
        text_width + 3.0 - max_vis_w
    } else {
        0.0
    };
    (bounds_left - scroll_x, scroll_x)
}

impl Element for SingleLineInputElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let line_h = (self.font_size_px * 1.42).round().max(18.0);
        let mut style = Style::default();
        style.flex_grow = 1.0;
        style.flex_shrink = 1.0;
        style.align_self = Some(AlignSelf::Stretch);
        style.size.width = gpui::relative(1.0).into();
        style.min_size.width = px(0.0).into();
        style.min_size.height = px(line_h).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Hitbox {
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_cursor_style(CursorStyle::IBeam, hitbox);

        let font = window.text_style().font();
        let font_size = px(self.font_size_px);
        let nominal_line_h = px((self.font_size_px * 1.42).round().max(18.0));
        let line_h = nominal_line_h;
        let text_y = bounds.origin.y + ((bounds.size.height - line_h) * 0.5).max(px(0.0));
        let caret_h = (line_h - px(3.0)).max(px((self.font_size_px + 2.0).max(14.0)));
        let caret_y = text_y + (line_h - caret_h) * 0.5;
        let has_preedit = self.focused && !self.preedit.is_empty();
        let is_empty = self.raw_text.is_empty() && !has_preedit;
        let view_id = window.current_view();

        if is_empty {
            let ph_text = sanitize_single_line_text(&self.placeholder);
            let shaped_ph = (!ph_text.is_empty()).then(|| {
                let run = TextRun {
                    len: ph_text.len(),
                    font: font.clone(),
                    color: Hsla::from(self.placeholder_color),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window.text_system().shape_line(
                    SharedString::from(ph_text),
                    font_size,
                    &[run],
                    None,
                )
            });
            let ph_w = shaped_ph.as_ref().map_or(0.0, |s| f32::from(s.width));
            let (caret_x_f, ph_x_f) = compute_empty_single_line_positions(
                f32::from(bounds.left()),
                f32::from(bounds.size.width),
                ph_w,
                self.focused,
                self.centered,
            );
            let caret_x = px(caret_x_f);
            if self.focused {
                let caret_anchor = Bounds::new(point(caret_x, caret_y), size(px(2.0), caret_h));
                record_ime_caret_anchor(window, self.anchor_key, caret_anchor, None);
            }
            let hb_down = hitbox.clone();
            let anchor_key = self.anchor_key;
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hb_down.is_hovered(window)
                {
                    unified_input_begin_mouse_selection(
                        cx,
                        anchor_key,
                        "",
                        0,
                        event.click_count,
                        event.modifiers.shift,
                        false,
                    );
                    notify_caret_activity();
                    cx.notify(view_id);
                }
            });
            let show_caret = self.focused && evaluate_and_schedule_caret_blink(window, cx, false);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                if show_caret {
                    window.paint_quad(
                        fill(
                            Bounds::new(point(caret_x, caret_y), size(px(2.0), caret_h)),
                            self.caret_color,
                        )
                        .corner_radii(px(1.0)),
                    );
                }
                if let Some(shaped) = shaped_ph {
                    let ph_origin = point(px(ph_x_f), text_y);
                    let _ = shaped.paint(ph_origin, line_h, window, cx);
                }
            });
            return;
        }

        let snap = if self.focused {
            unified_input_snapshot(cx, self.anchor_key, &self.raw_text, self.selected_all)
        } else {
            crate::components::ui::unified_text_edit::UnifiedInputSnapshot {
                cursor_byte: self.raw_text.len(),
                selected_range: None,
                scroll_x: 0.0,
                is_dragging: false,
                caret_moved_since_scroll: true,
            }
        };

        let raw_clean = sanitize_single_line_text(&self.raw_text);
        let committed_clean = if self.masked {
            "•".repeat(raw_clean.chars().count())
        } else {
            raw_clean.clone()
        };
        let preedit_clean = if has_preedit {
            sanitize_single_line_text(&self.preedit)
        } else {
            String::new()
        };
        let committed_len = committed_clean.len();
        let cursor_raw = clamp_char_boundary(&raw_clean, snap.cursor_byte);
        let cursor_disp = raw_byte_to_display_byte(&raw_clean, self.masked, cursor_raw)
            .min(committed_len);

        let sel_disp_range: Option<Range<usize>> = if self.focused && preedit_clean.is_empty() {
            snap.selected_range.as_ref().and_then(|r| {
                let s = raw_byte_to_display_byte(&raw_clean, self.masked, r.start)
                    .min(committed_len);
                let e = raw_byte_to_display_byte(&raw_clean, self.masked, r.end)
                    .min(committed_len);
                (s < e).then_some(s..e)
            })
        } else {
            None
        };

        let (full_text, runs, preedit_start_byte, caret_display_byte) = if preedit_clean.is_empty()
        {
            let run = TextRun {
                len: committed_len,
                font: font.clone(),
                color: Hsla::from(self.text_color),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let runs = if committed_len > 0 {
                vec![run]
            } else {
                Vec::new()
            };
            (committed_clean.clone(), runs, cursor_disp, cursor_disp)
        } else {
            let prefix = &committed_clean[..cursor_disp];
            let suffix = &committed_clean[cursor_disp..];
            let full = format!("{prefix}{preedit_clean}{suffix}");
            let mut runs = Vec::with_capacity(3);
            if !prefix.is_empty() {
                runs.push(TextRun {
                    len: prefix.len(),
                    font: font.clone(),
                    color: Hsla::from(self.text_color),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                });
            }
            runs.push(TextRun {
                len: preedit_clean.len(),
                font: font.clone(),
                color: Hsla::from(self.preedit_color),
                background_color: None,
                underline: Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(Hsla::from(self.preedit_underline_color)),
                    wavy: false,
                }),
                strikethrough: None,
            });
            if !suffix.is_empty() {
                runs.push(TextRun {
                    len: suffix.len(),
                    font: font.clone(),
                    color: Hsla::from(self.text_color),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                });
            }
            (
                full,
                runs,
                cursor_disp,
                cursor_disp + preedit_clean.len(),
            )
        };

        let shaped = Rc::new(window.text_system().shape_line(
            SharedString::from(full_text),
            font_size,
            &runs,
            None,
        ));
        let preedit_start_x = shaped.x_for_index(preedit_start_byte);
        let caret_raw_x = shaped.x_for_index(caret_display_byte);
        let text_w_f = f32::from(shaped.width);
        let bounds_w_f = f32::from(bounds.size.width).max(1.0);
        let max_scroll = (text_w_f + 3.0 - bounds_w_f).max(0.0);

        let (text_origin_x_f, next_scroll_x) = if self.focused {
            if snap.caret_moved_since_scroll || snap.is_dragging || max_scroll <= 0.0 {
                compute_single_line_caret_scroll(
                    f32::from(bounds.origin.x),
                    bounds_w_f,
                    text_w_f,
                    f32::from(caret_raw_x),
                    snap.scroll_x,
                    true,
                    self.centered,
                )
            } else {
                let held = snap.scroll_x.clamp(0.0, max_scroll);
                (f32::from(bounds.origin.x) - held, held)
            }
        } else {
            compute_single_line_caret_scroll(
                f32::from(bounds.origin.x),
                bounds_w_f,
                text_w_f,
                f32::from(caret_raw_x),
                0.0,
                false,
                self.centered,
            )
        };
        if self.focused {
            unified_input_update_scroll_x(cx, self.anchor_key, &self.raw_text, next_scroll_x);
        }

        let text_origin_x = px(text_origin_x_f);
        let text_origin = point(text_origin_x, text_y);
        let caret_x = (text_origin_x + caret_raw_x)
            .clamp(bounds.left(), (bounds.right() - px(2.0)).max(bounds.left()));

        if self.focused {
            let caret_anchor = Bounds::new(point(caret_x, caret_y), size(px(2.0), caret_h));
            let preedit_anchor = if !preedit_clean.is_empty() {
                let pre_left = (text_origin_x + preedit_start_x).max(bounds.left());
                let pre_w = (caret_x - pre_left).max(px(2.0));
                Some(Bounds::new(point(pre_left, caret_y), size(pre_w, caret_h)))
            } else {
                None
            };
            record_ime_caret_anchor(window, self.anchor_key, caret_anchor, preedit_anchor);
        }

        // Register unified mouse click, double/triple-click, Shift+click, drag selection,
        // and horizontal wheel scrolling directly on every single-line input element.
        let shaped_for_hit = if preedit_clean.is_empty() {
            Rc::clone(&shaped)
        } else {
            let run = TextRun {
                len: committed_len,
                font: font.clone(),
                color: Hsla::from(self.text_color),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            Rc::new(window.text_system().shape_line(
                SharedString::from(committed_clean.clone()),
                font_size,
                &[run],
                None,
            ))
        };

        {
            let hb_down = hitbox.clone();
            let shaped_down = Rc::clone(&shaped_for_hit);
            let committed_down = committed_clean.clone();
            let raw_down = self.raw_text.clone();
            let masked = self.masked;
            let anchor_key = self.anchor_key;
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hb_down.is_hovered(window)
                {
                    let local_x = event.position.x - text_origin_x;
                    let disp_byte = closest_utf8_index_for_x(&shaped_down, &committed_down, local_x);
                    let raw_byte = display_byte_to_raw_byte(&raw_down, masked, disp_byte);
                    unified_input_begin_mouse_selection(
                        cx,
                        anchor_key,
                        &raw_down,
                        raw_byte,
                        event.click_count,
                        event.modifiers.shift,
                        false,
                    );
                    notify_caret_activity();
                    cx.notify(view_id);
                }
            });
        }

        {
            let shaped_move = Rc::clone(&shaped_for_hit);
            let committed_move = committed_clean.clone();
            let raw_move = self.raw_text.clone();
            let masked = self.masked;
            let anchor_key = self.anchor_key;
            let focused_flag = self.focused;
            let bounds_move = bounds;
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase == DispatchPhase::Capture
                    && unified_input_is_dragging(cx, anchor_key, &raw_move)
                {
                    if !focused_flag && !bounds_move.contains(&event.position) && next_scroll_x == 0.0
                    {
                        // Still allow frame-0 drag before focus repaint commits.
                    }
                    let local_x = if event.position.x < bounds_move.left() {
                        let overflow = f32::from(bounds_move.left() - event.position.x);
                        px((next_scroll_x - overflow * 2.0).max(0.0))
                    } else if event.position.x > bounds_move.right() {
                        let overflow = f32::from(event.position.x - bounds_move.right());
                        px(next_scroll_x + bounds_w_f + overflow * 2.0)
                    } else {
                        event.position.x - text_origin_x
                    };
                    let disp_byte =
                        closest_utf8_index_for_x(&shaped_move, &committed_move, local_x);
                    let raw_byte = display_byte_to_raw_byte(&raw_move, masked, disp_byte);
                    let changed = unified_input_update_mouse_selection(
                        cx, anchor_key, &raw_move, raw_byte, false,
                    );
                    if changed || event.position.x < bounds_move.left() || event.position.x > bounds_move.right() {
                        notify_caret_activity();
                        cx.notify(view_id);
                    }
                    cx.stop_propagation();
                }
            });
        }

        {
            let raw_up = self.raw_text.clone();
            let anchor_key = self.anchor_key;
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                if phase == DispatchPhase::Capture
                    && event.button == MouseButton::Left
                    && unified_input_is_dragging(cx, anchor_key, &raw_up)
                {
                    unified_input_finish_mouse_selection(cx, anchor_key);
                    cx.notify(view_id);
                }
            });
        }

        if self.focused && max_scroll > 0.0 {
            let hb_wheel = hitbox.clone();
            let raw_wheel = self.raw_text.clone();
            let anchor_key = self.anchor_key;
            window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble && hb_wheel.is_hovered(window) {
                    let delta_px = match event.delta {
                        ScrollDelta::Pixels(p) => {
                            let dx = f32::from(p.x);
                            let dy = f32::from(p.y);
                            if dx.abs() >= dy.abs() { -dx } else { -dy }
                        }
                        ScrollDelta::Lines(l) => {
                            if l.x.abs() >= l.y.abs() {
                                -l.x * 24.0
                            } else {
                                -l.y * 24.0
                            }
                        }
                    };
                    if unified_input_wheel_scroll_x(cx, anchor_key, &raw_wheel, delta_px, max_scroll)
                    {
                        cx.notify(view_id);
                    }
                    cx.stop_propagation();
                }
            });
        }

        let show_caret = self.focused
            && (sel_disp_range.is_none() || !preedit_clean.is_empty())
            && evaluate_and_schedule_caret_blink(window, cx, !preedit_clean.is_empty());

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if let Some(ref sel_r) = sel_disp_range {
                let sel_left = text_origin_x + shaped.x_for_index(sel_r.start);
                let sel_right = text_origin_x + shaped.x_for_index(sel_r.end);
                let sel_w = (sel_right - sel_left).max(px(2.0));
                window.paint_quad(
                    fill(
                        Bounds::new(point(sel_left, caret_y), size(sel_w, caret_h)),
                        self.selection_bg,
                    )
                    .corner_radii(px(2.0)),
                );
            }
            let _ = shaped.paint(text_origin, line_h, window, cx);
            if show_caret {
                window.paint_quad(
                    fill(
                        Bounds::new(point(caret_x, caret_y), size(px(2.0), caret_h)),
                        self.caret_color,
                    )
                    .corner_radii(px(1.0)),
                );
            }
        });
    }
}

impl IntoElement for SingleLineInputElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

fn render_single_line_input_text_impl(
    props: SingleLineInputProps<'_>,
    centered: bool,
) -> AnyElement {
    let effective_preedit = if props.focused {
        props
            .preedit
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| active_shell_ime_preedit_for(props.anchor_key))
            .unwrap_or_default()
    } else {
        String::new()
    };
    SingleLineInputElement {
        raw_text: props.text.to_string(),
        masked: props.masked,
        preedit: effective_preedit,
        placeholder: props.placeholder.to_string(),
        focused: props.focused,
        selected_all: props.selected_all,
        centered,
        font_size_px: props.font_size_px,
        text_color: props.text_color,
        placeholder_color: props.placeholder_color,
        caret_color: props.caret_color,
        preedit_color: props.preedit_color,
        preedit_underline_color: props.preedit_underline_color,
        selection_bg: props.selection_bg,
        anchor_key: props.anchor_key,
    }
    .into_any_element()
}

/// Renders a unified single-line input text display element with blinking caret, baseline-underlined
/// IME preedit, automatic horizontal overflow scrolling, mouse selection, and exact IME anchor tracking.
pub fn render_single_line_input_text(props: SingleLineInputProps<'_>) -> AnyElement {
    render_single_line_input_text_impl(props, false)
}

/// Convenience wrapper rendering a unified single-line text input using the active theme palette.
#[allow(clippy::too_many_arguments)]
pub fn render_unified_single_line_input(
    text: &str,
    preedit: Option<&str>,
    placeholder: &str,
    focused: bool,
    masked: bool,
    selected_all: bool,
    font_size_px: f32,
    anchor_key: ImeAnchorKey,
    palette: &TdesktopThemePalette,
) -> AnyElement {
    let colors = unified_input_colors(palette);
    render_single_line_input_text_impl(
        SingleLineInputProps {
            text,
            preedit,
            placeholder,
            focused,
            masked,
            selected_all,
            font_size_px,
            text_color: colors.text,
            placeholder_color: colors.placeholder,
            caret_color: colors.caret,
            preedit_color: colors.preedit_text,
            preedit_underline_color: colors.preedit_underline,
            selection_bg: colors.selection_bg,
            anchor_key,
        },
        false,
    )
}

/// Convenience wrapper rendering a horizontally centered single-line text input (e.g. Dot-style
/// centered Bot Name pill) that automatically falls back to tail-scrolling when text overflows.
#[allow(clippy::too_many_arguments)]
pub fn render_unified_centered_single_line_input(
    text: &str,
    preedit: Option<&str>,
    placeholder: &str,
    focused: bool,
    masked: bool,
    selected_all: bool,
    font_size_px: f32,
    anchor_key: ImeAnchorKey,
    palette: &TdesktopThemePalette,
) -> AnyElement {
    let colors = unified_input_colors(palette);
    render_single_line_input_text_impl(
        SingleLineInputProps {
            text,
            preedit,
            placeholder,
            focused,
            masked,
            selected_all,
            font_size_px,
            text_color: colors.text,
            placeholder_color: colors.placeholder,
            caret_color: colors.caret,
            preedit_color: colors.preedit_text,
            preedit_underline_color: colors.preedit_underline,
            selection_bg: colors.selection_bg,
            anchor_key,
        },
        true,
    )
}

struct MultilineLayoutState {
    styled: StyledText,
    display_text: SharedString,
    raw_cursor: usize,
    preedit_len: usize,
    caret_display_byte: usize,
    has_selection: bool,
    caret_moved_since_scroll: bool,
}

/// Custom wrapping multi-line input element backed by [`UnifiedTextInputRegistry`] with:
/// - Multi-line selection highlight, exact caret placement, and inline mid-text IME preedit
/// - Click-to-caret, Shift+click, double-click word, triple-click line, and window-level drag selection
/// - Optional [`ScrollHandle`] caret auto-scroll + live content-height reporting for scrollbars
struct MultilineInputElement {
    raw_text: String,
    preedit: String,
    focused: bool,
    selected_all: bool,
    font_size_px: f32,
    caret_color: Rgba,
    preedit_color: Rgba,
    preedit_underline_color: Rgba,
    selection_bg: Rgba,
    anchor_key: ImeAnchorKey,
    scroll_handle: Option<ScrollHandle>,
    measured_content_height: Option<Rc<Cell<f32>>>,
}

impl Element for MultilineInputElement {
    type RequestLayoutState = MultilineLayoutState;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let snap = if self.focused {
            unified_input_snapshot(cx, self.anchor_key, &self.raw_text, self.selected_all)
        } else {
            crate::components::ui::unified_text_edit::UnifiedInputSnapshot {
                cursor_byte: self.raw_text.len(),
                selected_range: None,
                scroll_x: 0.0,
                is_dragging: false,
                caret_moved_since_scroll: false,
            }
        };
        let raw_cursor = clamp_char_boundary(&self.raw_text, snap.cursor_byte);
        let preedit = if self.focused {
            self.preedit.as_str()
        } else {
            ""
        };
        let preedit_len = preedit.len();
        let display_str = if preedit_len > 0 {
            format!(
                "{}{preedit}{}",
                &self.raw_text[..raw_cursor],
                &self.raw_text[raw_cursor..]
            )
        } else {
            self.raw_text.clone()
        };
        let caret_display_byte = raw_cursor + preedit_len;
        let display_text = SharedString::from(display_str);

        let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        let mut has_selection = false;
        if self.focused && preedit_len == 0 {
            if let Some(sel) = snap.selected_range {
                if sel.start < sel.end && sel.end <= display_text.len() {
                    has_selection = true;
                    highlights.push((
                        sel,
                        HighlightStyle {
                            background_color: Some(Hsla::from(self.selection_bg)),
                            ..Default::default()
                        },
                    ));
                }
            }
        }
        if preedit_len > 0 && raw_cursor + preedit_len <= display_text.len() {
            highlights.push((
                raw_cursor..raw_cursor + preedit_len,
                HighlightStyle {
                    color: Some(Hsla::from(self.preedit_color)),
                    underline: Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(Hsla::from(self.preedit_underline_color)),
                        wavy: false,
                    }),
                    ..Default::default()
                },
            ));
        }

        let mut styled = StyledText::new(display_text.clone());
        if !highlights.is_empty() {
            styled = styled.with_highlights(highlights);
        }
        let (layout_id, _) = styled.request_layout(None, inspector_id, window, cx);
        (
            layout_id,
            MultilineLayoutState {
                styled,
                display_text,
                raw_cursor,
                preedit_len,
                caret_display_byte,
                has_selection,
                caret_moved_since_scroll: snap.caret_moved_since_scroll,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        state
            .styled
            .prepaint(None, inspector_id, bounds, &mut (), window, cx);
        let h = f32::from(bounds.size.height);
        if let Some(ref cell) = self.measured_content_height {
            if h > 0.5 {
                cell.set(h);
            }
        }
        if self.focused && state.caret_moved_since_scroll {
            if let Some(ref scroll_handle) = self.scroll_handle {
                let viewport = scroll_handle.bounds();
                let vp_h = f32::from(viewport.size.height);
                if vp_h > 1.0 && h > vp_h {
                    let layout = state.styled.layout();
                    if let Some(caret_pos) = layout.position_for_index(state.caret_display_byte) {
                        let caret_rel_y = f32::from(caret_pos.y - bounds.origin.y);
                        let line_h = f32::from(layout.line_height()).max(self.font_size_px * 1.38);
                        let cur_off = scroll_handle.offset();
                        let visible_top = -f32::from(cur_off.y);
                        let visible_bottom = visible_top + vp_h;
                        let pad = 4.0;
                        let mut next_off_y = f32::from(cur_off.y);
                        if caret_rel_y < visible_top + pad {
                            next_off_y = -(caret_rel_y - pad).max(0.0);
                        } else if caret_rel_y + line_h > visible_bottom - pad {
                            let max_scroll = (h - vp_h).max(0.0);
                            next_off_y =
                                -((caret_rel_y + line_h + pad - vp_h).clamp(0.0, max_scroll));
                        }
                        if (next_off_y - f32::from(cur_off.y)).abs() > 0.5 {
                            scroll_handle.set_offset(point(cur_off.x, px(next_off_y)));
                        }
                    }
                }
            }
            unified_input_update_scroll_x(cx, self.anchor_key, &self.raw_text, 0.0);
        }
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let text_layout = state.styled.layout().clone();
        let view_id = window.current_view();
        window.set_cursor_style(CursorStyle::IBeam, hitbox);

        let raw_cursor = state.raw_cursor;
        let preedit_len = state.preedit_len;
        let raw_len = self.raw_text.len();
        let map_display_to_raw = move |display_byte: usize| -> usize {
            let raw_byte = if display_byte <= raw_cursor {
                display_byte
            } else if display_byte <= raw_cursor.saturating_add(preedit_len) {
                raw_cursor
            } else {
                display_byte.saturating_sub(preedit_len)
            };
            raw_byte.min(raw_len)
        };

        {
            let hb_down = hitbox.clone();
            let layout_down = text_layout.clone();
            let display_down = state.display_text.clone();
            let raw_down = self.raw_text.clone();
            let anchor_key = self.anchor_key;
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hb_down.is_hovered(window)
                {
                    let top = bounds.top() + px(0.5);
                    let bottom = (bounds.bottom() - px(0.5)).max(top);
                    let clamped_pos = point(event.position.x, event.position.y.clamp(top, bottom));
                    let disp_byte =
                        closest_byte_offset_for_position(&display_down, &layout_down, clamped_pos);
                    let raw_byte = map_display_to_raw(disp_byte);
                    unified_input_begin_mouse_selection(
                        cx,
                        anchor_key,
                        &raw_down,
                        raw_byte,
                        event.click_count,
                        event.modifiers.shift,
                        true,
                    );
                    notify_caret_activity();
                    cx.notify(view_id);
                }
            });
        }

        {
            let layout_move = text_layout.clone();
            let display_move = state.display_text.clone();
            let raw_move = self.raw_text.clone();
            let anchor_key = self.anchor_key;
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase == DispatchPhase::Capture
                    && unified_input_is_dragging(cx, anchor_key, &raw_move)
                {
                    let raw_byte = if event.position.y < bounds.top() {
                        0
                    } else if event.position.y > bounds.bottom() {
                        raw_move.len()
                    } else {
                        let disp_byte = closest_byte_offset_for_position(
                            &display_move,
                            &layout_move,
                            event.position,
                        );
                        map_display_to_raw(disp_byte)
                    };
                    if unified_input_update_mouse_selection(
                        cx, anchor_key, &raw_move, raw_byte, true,
                    ) {
                        notify_caret_activity();
                        cx.notify(view_id);
                    }
                    cx.stop_propagation();
                }
            });
        }

        {
            let raw_up = self.raw_text.clone();
            let anchor_key = self.anchor_key;
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                if phase == DispatchPhase::Capture
                    && event.button == MouseButton::Left
                    && unified_input_is_dragging(cx, anchor_key, &raw_up)
                {
                    unified_input_finish_mouse_selection(cx, anchor_key);
                    cx.notify(view_id);
                }
            });
        }

        state
            .styled
            .paint(None, inspector_id, bounds, &mut (), &mut (), window, cx);

        if self.focused {
            let lh = f32::from(text_layout.line_height()).max((self.font_size_px * 1.38).max(18.0));
            let fallback_caret_pos = if state.caret_display_byte == state.display_text.len()
                && state.display_text.ends_with('\n')
            {
                point(bounds.left(), (bounds.bottom() - px(lh)).max(bounds.top()))
            } else {
                bounds.origin
            };
            let caret_pos = text_layout
                .position_for_index(state.caret_display_byte)
                .unwrap_or(fallback_caret_pos);
            let caret_h = (lh - 3.0).max((self.font_size_px + 2.0).max(14.0));
            let caret_y = caret_pos.y + px((lh - caret_h) * 0.5);
            let caret_x = caret_pos
                .x
                .min((bounds.right() - px(2.0)).max(bounds.left()))
                .max(bounds.left());

            let caret_anchor = Bounds::new(point(caret_x, caret_y), size(px(2.0), px(caret_h)));
            let preedit_anchor = if state.preedit_len > 0 {
                let pre_pos = text_layout
                    .position_for_index(state.raw_cursor)
                    .unwrap_or(caret_pos);
                let pre_x = pre_pos
                    .x
                    .min((bounds.right() - px(2.0)).max(bounds.left()))
                    .max(bounds.left());
                let pre_y = pre_pos.y + px((lh - caret_h) * 0.5);
                let pre_w = if (f32::from(pre_pos.y) - f32::from(caret_pos.y)).abs() < 1.0 {
                    (caret_x - pre_x).max(px(2.0))
                } else {
                    (bounds.right() - pre_x).max(px(2.0))
                };
                Some(Bounds::new(point(pre_x, pre_y), size(pre_w, px(caret_h))))
            } else {
                None
            };
            record_ime_caret_anchor(window, self.anchor_key, caret_anchor, preedit_anchor);

            let show_caret = (!state.has_selection || state.preedit_len > 0)
                && evaluate_and_schedule_caret_blink(window, cx, state.preedit_len > 0);
            if show_caret {
                window.paint_quad(
                    fill(
                        Bounds::new(point(caret_x, caret_y), size(px(2.0), px(caret_h))),
                        self.caret_color,
                    )
                    .corner_radii(px(1.0)),
                );
            }
        }
    }
}

impl IntoElement for MultilineInputElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[allow(clippy::too_many_arguments)]
fn build_unified_multiline_body(
    text: &str,
    preedit: Option<&str>,
    placeholder: &str,
    focused: bool,
    selected_all: bool,
    font_size_px: f32,
    anchor_key: ImeAnchorKey,
    palette: &TdesktopThemePalette,
    scroll_handle: Option<ScrollHandle>,
    measured_content_height: Option<Rc<Cell<f32>>>,
) -> AnyElement {
    let colors = unified_input_colors(palette);
    let pre_owned = if focused {
        preedit
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| active_shell_ime_preedit_for(anchor_key))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let is_empty = text.is_empty() && pre_owned.is_empty();
    let line_h = px((font_size_px * 1.42).round().max(18.0));
    let caret_h = px((font_size_px + 2.5).max(15.0));

    if is_empty {
        if let Some(ref cell) = measured_content_height {
            cell.set(f32::from(line_h));
        }
        return div()
            .w_full()
            .min_w(px(0.0))
            .min_h(line_h)
            .flex()
            .items_center()
            .text_size(px(font_size_px))
            .line_height(line_h)
            .when(focused, |row| {
                row.child(div().mr(px(2.0)).flex_shrink_0().child(blinking_caret(
                    caret_h,
                    colors.caret,
                    anchor_key,
                    false,
                )))
            })
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(colors.placeholder)
                    .child(placeholder.to_string()),
            )
            .into_any_element();
    }

    div()
        .w_full()
        .min_w(px(0.0))
        .text_size(px(font_size_px))
        .line_height(line_h)
        .text_color(colors.text)
        .child(MultilineInputElement {
            raw_text: text.to_string(),
            preedit: pre_owned,
            focused,
            selected_all,
            font_size_px,
            caret_color: colors.caret,
            preedit_color: colors.preedit_text,
            preedit_underline_color: colors.preedit_underline,
            selection_bg: colors.selection_bg,
            anchor_key,
            scroll_handle,
            measured_content_height,
        })
        .into_any_element()
}

/// Renders a unified multi-line text input body (with wrapping, selection highlight,
/// click/drag selection, baseline-underlined mid-text IME preedit, blinking caret, and IME anchor).
#[allow(clippy::too_many_arguments)]
pub fn render_unified_multiline_input(
    text: &str,
    preedit: Option<&str>,
    placeholder: &str,
    focused: bool,
    selected_all: bool,
    font_size_px: f32,
    anchor_key: ImeAnchorKey,
    palette: &TdesktopThemePalette,
) -> AnyElement {
    build_unified_multiline_body(
        text,
        preedit,
        placeholder,
        focused,
        selected_all,
        font_size_px,
        anchor_key,
        palette,
        None,
        None,
    )
}

/// Renders a unified auto-expanding, vertically scrollable multi-line text input with a visible
/// subtle scrollbar thumb whenever text overflows `max_height_px` (used by floating chat/bot docks).
#[allow(clippy::too_many_arguments)]
pub fn render_unified_scrollable_multiline_input(
    scroll_id: impl Into<ElementId>,
    scroll_handle: &ScrollHandle,
    text: &str,
    preedit: Option<&str>,
    placeholder: &str,
    focused: bool,
    selected_all: bool,
    font_size_px: f32,
    max_height_px: f32,
    anchor_key: ImeAnchorKey,
    palette: &TdesktopThemePalette,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let thumb_color = if palette.mode.is_dark() {
        Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.34,
        }
    } else {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.28,
        }
    };
    let track_color = if palette.mode.is_dark() {
        Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.08,
        }
    } else {
        ob.border_hairline()
    };
    let measured_content_h = Rc::new(Cell::new(0.0f32));
    let body = build_unified_multiline_body(
        text,
        preedit,
        placeholder,
        focused,
        selected_all,
        font_size_px,
        anchor_key,
        palette,
        Some(scroll_handle.clone()),
        Some(Rc::clone(&measured_content_h)),
    );

    let sh_paint = scroll_handle.clone();
    let measured_paint = Rc::clone(&measured_content_h);
    let scrollbar_overlay = gpui::canvas(
        |bounds, _, _| bounds,
        move |bounds, _, window, cx| {
            let vp_h = f32::from(sh_paint.bounds().size.height).max(f32::from(bounds.size.height));
            let max_off = f32::from(sh_paint.max_offset().height);
            let content_h = measured_paint.get().max(vp_h + max_off);
            let effective_max = max_off.max((content_h - vp_h).max(0.0));
            if effective_max <= 1.5 || vp_h <= 8.0 {
                return;
            }
            let track_h = (f32::from(bounds.size.height) - 4.0).max(12.0);
            let track_top = f32::from(bounds.origin.y) + 2.0;
            let track_w = 4.0f32;
            let track_x = f32::from(bounds.right()) - track_w - 1.0;
            let visible_ratio = (vp_h / content_h.max(vp_h)).clamp(0.18, 1.0);
            let thumb_h = (track_h * visible_ratio).clamp(20.0, track_h);
            let scrolled = (-f32::from(sh_paint.offset().y)).clamp(0.0, effective_max);
            let scroll_frac = (scrolled / effective_max).clamp(0.0, 1.0);
            let thumb_y = track_top + (track_h - thumb_h) * scroll_frac;

            window.paint_quad(
                fill(
                    Bounds::new(point(px(track_x), px(track_top)), size(px(track_w), px(track_h))),
                    track_color,
                )
                .corner_radii(px(2.0)),
            );
            window.paint_quad(
                fill(
                    Bounds::new(point(px(track_x), px(thumb_y)), size(px(track_w), px(thumb_h))),
                    thumb_color,
                )
                .corner_radii(px(2.0)),
            );

            // Allow clicking directly along the vertical scrollbar track to jump-scroll immediately.
            let sh_click = sh_paint.clone();
            let view_id = window.current_view();
            let click_rect = Bounds::new(
                point(px(track_x - 4.0), px(track_top)),
                size(px(track_w + 8.0), px(track_h)),
            );
            window.on_mouse_event(move |event: &MouseDownEvent, phase, _window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && click_rect.contains(&event.position)
                {
                    let rel = ((f32::from(event.position.y) - track_top - thumb_h * 0.5)
                        / (track_h - thumb_h).max(1.0))
                    .clamp(0.0, 1.0);
                    let next_y = -(rel * effective_max);
                    let cur = sh_click.offset();
                    sh_click.set_offset(point(cur.x, px(next_y)));
                    cx.notify(view_id);
                    cx.stop_propagation();
                }
            });
            let _ = cx;
        },
    )
    .absolute()
    .inset_0();

    div()
        .relative()
        .w_full()
        .min_w(px(0.0))
        .child(
            div()
                .id(scroll_id)
                .w_full()
                .min_w(px(0.0))
                .max_h(px(max_height_px))
                .pr(px(10.0))
                .overflow_y_scroll()
                .track_scroll(scroll_handle)
                .child(body),
        )
        .child(scrollbar_overlay)
        .into_any_element()
}

#[cfg(test)]
mod caret_blink_scheduler_tests {
    use super::*;

    #[std::prelude::v1::test]
    fn register_caret_blink_tick_coalesces_future_and_replaces_stale_past_entries() {
        let mut ticks: HashMap<u32, CaretBlinkTick> = HashMap::new();
        let gen1 = register_caret_blink_tick(&mut ticks, 1, 1000, 1530)
            .expect("first tick must register");
        // Coalesce later wake-up when existing tick is still in the future
        assert!(register_caret_blink_tick(&mut ticks, 1, 1200, 1730).is_none());
        // Preempt with an earlier still-future wake-up
        let gen2 = register_caret_blink_tick(&mut ticks, 1, 1200, 1400)
            .expect("earlier future tick must preempt");
        assert_ne!(gen1, gen2);
        // Once now_ms advances past existing.fire_at_ms (stale/dropped tick), must replace cleanly
        let gen3 = register_caret_blink_tick(&mut ticks, 1, 2000, 2530)
            .expect("stale past tick must be replaced so blinking never stalls");
        assert_ne!(gen2, gen3);
        assert!(!consume_caret_blink_tick(&mut ticks, &1, gen2));
        assert!(consume_caret_blink_tick(&mut ticks, &1, gen3));
        assert!(ticks.is_empty());
    }

    #[std::prelude::v1::test]
    fn caret_blink_freezes_solid_visible_after_idle_timeout() {
        assert_eq!(CARET_BLINK_IDLE_FREEZE_MS, 12_000);
        // Active period (< 12s) still blinks cleanly
        assert_eq!(compute_caret_blink_phase(5000, 5000), (true, 530));
        assert_eq!(compute_caret_blink_phase(5530, 5000), (false, 530));
        // At and past idle freeze timeout -> solid visible with 0ms delay (no timer scheduled)
        assert_eq!(
            compute_caret_blink_phase(5000 + CARET_BLINK_IDLE_FREEZE_MS, 5000),
            (true, 0)
        );
        assert_eq!(
            compute_caret_blink_phase(5000 + CARET_BLINK_IDLE_FREEZE_MS + 60_000, 5000),
            (true, 0)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_non_empty_text_centers_when_fitting_and_tail_scrolls_on_overflow() {
        let (origin_x, scroll_x) = compute_single_line_horizontal_layout(100.0, 240.0, 120.0, true, true);
        assert!((origin_x - 160.0).abs() < 0.01);
        assert!((scroll_x - 0.0).abs() < 0.01);

        let (overflow_x, overflow_scroll) =
            compute_single_line_horizontal_layout(100.0, 240.0, 300.0, true, true);
        assert!((overflow_scroll - 63.0).abs() < 0.01);
        assert!((overflow_x - 37.0).abs() < 0.01);

        let (unfocused_overflow_x, unfocused_scroll) =
            compute_single_line_horizontal_layout(100.0, 240.0, 300.0, false, true);
        assert!((unfocused_scroll - 0.0).abs() < 0.01);
        assert!((unfocused_overflow_x - 100.0).abs() < 0.01);
    }

    #[test]
    fn left_aligned_layout_preserves_legacy_origin_and_tail_scroll() {
        let (origin_x, scroll_x) =
            compute_single_line_horizontal_layout(40.0, 200.0, 80.0, false, false);
        assert!((origin_x - 40.0).abs() < 0.01);
        assert!((scroll_x - 0.0).abs() < 0.01);

        let (overflow_x, overflow_scroll) =
            compute_single_line_horizontal_layout(40.0, 200.0, 260.0, true, false);
        assert!((overflow_scroll - 63.0).abs() < 0.01);
        assert!((overflow_x - (-23.0)).abs() < 0.01);
    }

    #[test]
    fn centered_empty_input_centers_caret_and_placeholder() {
        let (caret_x, ph_x) = compute_empty_single_line_positions(100.0, 240.0, 90.0, true, true);
        assert!((caret_x - 173.25).abs() < 0.01);
        assert!((ph_x - 176.75).abs() < 0.01);

        let (caret_only_x, _) = compute_empty_single_line_positions(100.0, 240.0, 0.0, true, true);
        assert!((caret_only_x - 220.0).abs() < 0.01);

        let (left_caret_x, left_ph_x) =
            compute_empty_single_line_positions(100.0, 240.0, 90.0, true, false);
        assert!((left_caret_x - 100.0).abs() < 0.01);
        assert!((left_ph_x - 103.5).abs() < 0.01);
    }
}
