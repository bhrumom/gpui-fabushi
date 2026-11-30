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

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::{
    div, fill, point, px, rgb, size, AnyElement, AnyWindowHandle, App, AppContext, AsyncApp,
    Bounds, ContentMask, CursorStyle, Element, ElementId, EntityId, GlobalElementId, Hitbox,
    HitboxBehavior, Hsla, InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, Rgba,
    SharedString, Size, Style, Styled, TextRun, UnderlineStyle, Window,
};
use parking_lot::Mutex;

use crate::theme::TdesktopThemePalette;

/// Standard native macOS / desktop caret blink half-period (`530ms` ON, `530ms` OFF).
pub const CARET_BLINK_HALF_PERIOD_MS: u64 = 530;

/// Full blink cycle period (`1060ms`).
pub const CARET_BLINK_CYCLE_MS: u64 = CARET_BLINK_HALF_PERIOD_MS * 2;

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
static IME_ANCHOR_REGISTRY: OnceLock<Mutex<HashMap<(AnyWindowHandle, ImeAnchorKey), PaintedImeAnchor>>> =
    OnceLock::new();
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
#[inline]
pub fn compute_caret_blink_phase(now_ms: u64, last_activity_ms: u64) -> (bool, u64) {
    if now_ms <= last_activity_ms {
        return (true, CARET_BLINK_HALF_PERIOD_MS);
    }
    let elapsed = now_ms - last_activity_ms;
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
    fire_at_ms: u64,
) -> Option<u64> {
    if let Some(existing) = ticks.get(&key) {
        // Keep the earliest pending wake-up; coalesce equal or later redundant schedules.
        if existing.fire_at_ms <= fire_at_ms {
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
    let win_handle = window.window_handle();
    let view_id = window.current_view();
    let key = (win_handle, view_id);
    let fire_at_ms = now_ms.saturating_add(delay_ms);
    let scheduled = PENDING_BLINK_TICKS.get_or_init(|| Mutex::new(HashMap::new()));
    let Some(generation) = register_caret_blink_tick(&mut scheduled.lock(), key, fire_at_ms) else {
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
        style.size.width = px(1.5).into();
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
        let anchor_h = bounds.size.height.max(px(16.0));
        let caret_anchor = Bounds::new(bounds.origin, size(px(2.0), anchor_h));
        if self.preserve_preedit {
            let existing_preedit = IME_ANCHOR_REGISTRY
                .get()
                .and_then(|r| r.lock().get(&(window.window_handle(), self.anchor_key)).copied())
                .and_then(|a| a.preedit_bounds);
            record_ime_caret_anchor(window, self.anchor_key, caret_anchor, existing_preedit);
        } else {
            record_ime_caret_anchor(window, self.anchor_key, caret_anchor, None);
        }

        if evaluate_and_schedule_caret_blink(window, cx, self.force_visible) {
            window.paint_quad(
                fill(
                    Bounds::new(bounds.origin, size(px(1.5), bounds.size.height)),
                    self.color,
                )
                .corner_radii(px(0.75)),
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
/// - Caret positioned cleanly BEFORE placeholder when empty & focused
/// - Subtle baseline underline on IME preedit without layout jumping
/// - Automatic horizontal tail-scrolling when focused text overflows narrow search boxes
/// - Pixel-exact window-space IME caret & preedit anchor registration
/// - Native 530ms blinking caret + I-beam cursor
struct SingleLineInputElement {
    committed: String,
    preedit: String,
    placeholder: String,
    focused: bool,
    selected_all: bool,
    font_size_px: f32,
    text_color: Rgba,
    placeholder_color: Rgba,
    caret_color: Rgba,
    preedit_color: Rgba,
    preedit_underline_color: Rgba,
    selection_bg: Rgba,
    anchor_key: ImeAnchorKey,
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
        style.size.width = gpui::relative(1.0).into();
        style.min_size.width = px(0.0).into();
        style.size.height = px(line_h).into();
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
        let line_h = bounds.size.height.max(px((self.font_size_px * 1.42).round().max(18.0)));
        let caret_h = (line_h - px(3.0)).max(px((self.font_size_px + 2.0).max(14.0)));
        let caret_y = bounds.origin.y + (line_h - caret_h) * 0.5;
        let has_preedit = self.focused && !self.preedit.is_empty();
        let is_empty = self.committed.is_empty() && !has_preedit;

        if is_empty {
            let caret_x = bounds.left();
            if self.focused {
                let caret_anchor = Bounds::new(point(caret_x, caret_y), size(px(2.0), caret_h));
                record_ime_caret_anchor(window, self.anchor_key, caret_anchor, None);
            }
            let ph_text = sanitize_single_line_text(&self.placeholder);
            let show_caret = self.focused && evaluate_and_schedule_caret_blink(window, cx, false);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                if show_caret {
                    window.paint_quad(
                        fill(
                            Bounds::new(point(caret_x, caret_y), size(px(1.5), caret_h)),
                            self.caret_color,
                        )
                        .corner_radii(px(0.75)),
                    );
                }
                if !ph_text.is_empty() {
                    let run = TextRun {
                        len: ph_text.len(),
                        font: font.clone(),
                        color: Hsla::from(self.placeholder_color),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped = window.text_system().shape_line(
                        SharedString::from(ph_text),
                        font_size,
                        &[run],
                        None,
                    );
                    let ph_origin = point(
                        bounds.origin.x + px(if self.focused { 2.5 } else { 0.0 }),
                        bounds.origin.y,
                    );
                    let _ = shaped.paint(ph_origin, line_h, window, cx);
                }
            });
            return;
        }

        let committed_clean = sanitize_single_line_text(&self.committed);
        let preedit_clean = if has_preedit {
            sanitize_single_line_text(&self.preedit)
        } else {
            String::new()
        };
        let committed_len = committed_clean.len();
        let full_text = if preedit_clean.is_empty() {
            committed_clean
        } else {
            format!("{committed_clean}{preedit_clean}")
        };

        let mut runs = Vec::with_capacity(2);
        if committed_len > 0 {
            runs.push(TextRun {
                len: committed_len,
                font: font.clone(),
                color: Hsla::from(self.text_color),
                background_color: (self.focused && self.selected_all)
                    .then(|| Hsla::from(self.selection_bg)),
                underline: None,
                strikethrough: None,
            });
        }
        if !preedit_clean.is_empty() {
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
        }

        let shaped = window.text_system().shape_line(
            SharedString::from(full_text),
            font_size,
            &runs,
            None,
        );
        let preedit_start_x = shaped.x_for_index(committed_len);
        let caret_raw_x = shaped.width;
        let max_vis_w = bounds.size.width.max(px(1.0));
        let scroll_x = if self.focused && caret_raw_x + px(3.0) > max_vis_w {
            caret_raw_x + px(3.0) - max_vis_w
        } else {
            px(0.0)
        };

        let text_origin = point(bounds.origin.x - scroll_x, bounds.origin.y);
        let caret_x = (bounds.origin.x + caret_raw_x - scroll_x)
            .clamp(bounds.left(), (bounds.right() - px(1.5)).max(bounds.left()));

        if self.focused {
            let caret_anchor = Bounds::new(point(caret_x, caret_y), size(px(2.0), caret_h));
            let preedit_anchor = if !preedit_clean.is_empty() {
                let pre_left = (bounds.origin.x + preedit_start_x - scroll_x).max(bounds.left());
                let pre_w = (caret_x - pre_left).max(px(2.0));
                Some(Bounds::new(point(pre_left, caret_y), size(pre_w, caret_h)))
            } else {
                None
            };
            record_ime_caret_anchor(window, self.anchor_key, caret_anchor, preedit_anchor);
        }

        let show_caret = self.focused
            && !(self.selected_all && preedit_clean.is_empty())
            && evaluate_and_schedule_caret_blink(window, cx, !preedit_clean.is_empty());

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if self.focused && self.selected_all && committed_len > 0 {
                let _ = shaped.paint_background(text_origin, line_h, window, cx);
            }
            let _ = shaped.paint(text_origin, line_h, window, cx);
            if show_caret {
                window.paint_quad(
                    fill(
                        Bounds::new(point(caret_x, caret_y), size(px(1.5), caret_h)),
                        self.caret_color,
                    )
                    .corner_radii(px(0.75)),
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

/// Renders a unified single-line input text display element with blinking caret, baseline-underlined
/// IME preedit, automatic horizontal overflow scrolling, and exact IME candidate anchor tracking.
pub fn render_single_line_input_text(props: SingleLineInputProps<'_>) -> AnyElement {
    let committed = if props.masked {
        "•".repeat(props.text.chars().count())
    } else {
        props.text.to_string()
    };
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
        committed,
        preedit: effective_preedit,
        placeholder: props.placeholder.to_string(),
        focused: props.focused,
        selected_all: props.selected_all,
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
    render_single_line_input_text(SingleLineInputProps {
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
    })
}

/// Renders a unified multi-line text input body (with wrapping, caret before placeholder when empty,
/// baseline-underlined IME preedit, and blinking caret + IME anchor tracking).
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
    let colors = unified_input_colors(palette);
    let pre_owned = if focused {
        preedit
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| active_shell_ime_preedit_for(anchor_key))
    } else {
        None
    };
    let pre = pre_owned.as_deref();
    let is_empty = text.is_empty() && pre.is_none();
    let caret_h = px((font_size_px + 2.5).max(15.0));

    let mut row = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_wrap()
        .items_center()
        .text_size(px(font_size_px));

    if is_empty {
        if focused {
            row = row.child(
                div()
                    .mr(px(2.0))
                    .flex_shrink_0()
                    .child(blinking_caret(caret_h, colors.caret, anchor_key, false)),
            );
        }
        row = row.child(
            div()
                .text_color(colors.placeholder)
                .child(placeholder.to_string()),
        );
    } else {
        if !text.is_empty() {
            row = row.child(
                div()
                    .when(focused && selected_all, |el| {
                        el.bg(colors.selection_bg).rounded(px(3.0))
                    })
                    .text_color(colors.text)
                    .child(text.to_string()),
            );
        }
        if let Some(p) = pre {
            row = row.child(
                div()
                    .relative()
                    .border_b_1()
                    .border_color(colors.preedit_underline)
                    .text_color(colors.preedit_text)
                    .child(p.to_string())
                    .child(
                        gpui::canvas(
                            |bounds, _, _| bounds,
                            move |bounds, _, window, _| {
                                record_ime_preedit_anchor(window, anchor_key, bounds);
                            },
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    ),
            );
        }
        if focused && !(selected_all && pre.is_none()) {
            row = row.child(
                div().ml(px(0.5)).flex_shrink_0().child(
                    blinking_caret_preserving_preedit(
                        caret_h,
                        colors.caret,
                        anchor_key,
                        pre.is_some(),
                    ),
                ),
            );
        }
    }
    row.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caret_blink_phase_starts_solid_on_activity_and_toggles_every_half_period() {
        // Right after keystroke/focus: solid ON for 530ms
        assert_eq!(compute_caret_blink_phase(1000, 1000), (true, 530));
        assert_eq!(compute_caret_blink_phase(1200, 1000), (true, 330));
        assert_eq!(compute_caret_blink_phase(1529, 1000), (true, 16));

        // Second half-cycle [530, 1060): OFF
        assert_eq!(compute_caret_blink_phase(1530, 1000), (false, 530));
        assert_eq!(compute_caret_blink_phase(1800, 1000), (false, 260));

        // Next full cycle [1060, 1590): ON again
        assert_eq!(compute_caret_blink_phase(2060, 1000), (true, 530));
        assert_eq!(compute_caret_blink_phase(2590, 1000), (false, 530));

        // Clock skew safety (now < last_activity) stays solid ON
        assert_eq!(compute_caret_blink_phase(900, 1000), (true, 530));
    }

    #[test]
    fn caret_blink_tick_dedup_keeps_earliest_and_invalidates_stale_generation() {
        let mut ticks: HashMap<u64, CaretBlinkTick> = HashMap::new();
        let g1 = register_caret_blink_tick(&mut ticks, 1, 2000).expect("initial tick");
        // Later or equal tick is coalesced
        assert_eq!(register_caret_blink_tick(&mut ticks, 1, 2000), None);
        assert_eq!(register_caret_blink_tick(&mut ticks, 1, 2500), None);
        // Earlier wake-up supersedes pending tick
        let g2 = register_caret_blink_tick(&mut ticks, 1, 1600).expect("earlier tick");
        assert_ne!(g1, g2);
        // Stale generation is ignored
        assert!(!consume_caret_blink_tick(&mut ticks, &1, g1));
        assert!(ticks.contains_key(&1));
        // Current generation consumes cleanly
        assert!(consume_caret_blink_tick(&mut ticks, &1, g2));
        assert!(ticks.is_empty());
    }

    #[test]
    fn clamp_ime_bounds_prevents_negative_top_edge_floating() {
        let vp = size(px(1280.0), px(800.0));
        // Regression test for the exact size_0() canvas bug: caret_y = -36px
        let broken = Bounds::new(point(px(-140.0), px(-36.0)), size(px(0.0), px(0.0)));
        let clamped = clamp_ime_bounds_to_viewport(broken, vp);
        assert!(f32::from(clamped.origin.x) >= 8.0);
        assert!(f32::from(clamped.origin.y) >= 8.0);
        assert!(f32::from(clamped.size.width) >= 2.0);
        assert!(f32::from(clamped.size.height) >= 16.0);

        // Normal bottom-area composer caret remains pixel-exact
        let composer = Bounds::new(point(px(480.0), px(742.0)), size(px(46.0), px(20.0)));
        let exact = clamp_ime_bounds_to_viewport(composer, vp);
        assert_eq!(exact.origin.x, px(480.0));
        assert_eq!(exact.origin.y, px(742.0));
        assert_eq!(exact.size.width, px(46.0));
        assert_eq!(exact.size.height, px(20.0));
    }

    #[test]
    fn sanitize_single_line_text_removes_newlines_for_shape_line() {
        assert_eq!(sanitize_single_line_text("hello"), "hello");
        assert_eq!(sanitize_single_line_text("a\r\nb\nc\rd"), "a b c d");
    }
}
