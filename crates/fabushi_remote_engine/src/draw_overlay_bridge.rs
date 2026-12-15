//! Native Guide / Draw overlay bridge (`NativeDrawOverlayManager`).
//!
//! Synchronizes compact overlay annotation primitives (boxes, circles, ellipses, lines,
//! curved/straight arrows, strokes, step badges, labels, cards, and markdown answer cards)
//! with macOS's multi-display click-through `FabushiDrawOverlayController` while maintaining
//! a pure-Rust state store on Linux, Windows, and headless tests.
//!
//! Security & UX guarantees:
//! - Mandatory Fabushi anti-spoofing attribution (`brand_mark = "F"`, `brand_header = "Fabushi"`).
//! - Tracks selective click-through geometry (`own_taking_clicks_rects` for solid cards/labels
//!   vs `own_click_through_rects` for hollow shape interiors so underlying controls remain clickable).
//! - Explicit `visible_to_capture` toggle synchronized with macOS `SCContentFilter` exclusion so
//!   model visibility of drawings is strictly opt-in.

use crate::error::EngineResult;
use crate::platform_guards::GuardRect;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Maximum simultaneous draw annotations retained on screen before evicting oldest non-kept items.
pub const MAX_NATIVE_DRAW_PRIMITIVES: usize = 24;

/// Maximum pinned (`keep = true`) annotations allowed simultaneously.
pub const MAX_NATIVE_KEPT_PRIMITIVES: usize = 8;

/// Mandatory anti-spoofing brand badge rendered on Fabushi draw pills/labels.
pub const FABUSHI_DRAW_BRAND_MARK: &str = "F";

/// Mandatory anti-spoofing brand header rendered on Fabushi draw cards & answer cards.
pub const FABUSHI_DRAW_BRAND_HEADER: &str = "Fabushi";

/// Minimum alpha channel permitted on draw overlays (blocks invisible click-traps / spoofing).
pub const MIN_NATIVE_DRAW_ALPHA: u8 = 0x40;

/// Supported native overlay drawing primitive shapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeDrawKind {
    Box,
    Circle,
    Ellipse,
    Line,
    Arrow,
    Stroke,
    StepBadge,
    Label,
    Card,
    AnswerCard,
}

impl NativeDrawKind {
    /// Returns `true` for interactive solid overlay elements whose full rectangle captures clicks,
    /// as opposed to hollow highlight shapes whose interior stays click-through.
    pub const fn takes_full_rect_clicks(self) -> bool {
        matches!(
            self,
            Self::StepBadge | Self::Label | Self::Card | Self::AnswerCard
        )
    }
}

/// Wire-ready native overlay drawing primitive synchronized with AppKit / GPUI overlay panels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeDrawPrimitive {
    pub id: String,
    pub kind: NativeDrawKind,
    /// Bounding rectangle `[x, y, width, height]` in global logical screen coordinates.
    pub rect: [i32; 4],
    /// Polyline / start-end points `[(x, y), ...]` in global logical screen coordinates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<[i32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_number: Option<u8>,
    /// ARGB hex color (`0xAARRGGBB`, alpha clamped >= [`MIN_NATIVE_DRAW_ALPHA`]).
    pub color_argb: u32,
    pub line_width: f32,
    #[serde(default)]
    pub straight: bool,
    #[serde(default)]
    pub keep: bool,
    /// Mandatory anti-spoofing mark (`"F"`).
    pub brand_mark: String,
    /// Mandatory anti-spoofing card header (`"Fabushi"`).
    pub brand_header: String,
}

impl NativeDrawPrimitive {
    /// Constructs a sanitized primitive with enforced Fabushi brand attribution and alpha floor.
    pub fn new(id: impl Into<String>, kind: NativeDrawKind, rect: [i32; 4]) -> Self {
        Self {
            id: id.into(),
            kind,
            rect,
            points: Vec::new(),
            label: None,
            body: None,
            step_number: None,
            color_argb: 0xFFFF_7A1A, // Fabushi guide amber-orange
            line_width: 3.0,
            straight: false,
            keep: false,
            brand_mark: FABUSHI_DRAW_BRAND_MARK.to_string(),
            brand_header: FABUSHI_DRAW_BRAND_HEADER.to_string(),
        }
    }

    /// Normalizes alpha floor, line width, and mandatory Fabushi anti-spoofing brand fields.
    pub fn sanitized(mut self) -> Self {
        let alpha = ((self.color_argb >> 24) & 0xFF) as u8;
        if alpha < MIN_NATIVE_DRAW_ALPHA {
            self.color_argb =
                (u32::from(MIN_NATIVE_DRAW_ALPHA) << 24) | (self.color_argb & 0x00FF_FFFF);
        }
        self.line_width = self.line_width.clamp(1.0, 24.0);
        self.brand_mark = FABUSHI_DRAW_BRAND_MARK.to_string();
        self.brand_header = FABUSHI_DRAW_BRAND_HEADER.to_string();
        self
    }
}

/// Complete synchronized snapshot of Fabushi's native Guide / Draw overlay layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NativeDrawOverlayState {
    pub primitives: Vec<NativeDrawPrimitive>,
    pub visible_to_capture: bool,
    /// Rectangles where Fabushi's own overlay actively intercepts clicks (cards, answer cards,
    /// labels, step badges, or confirm pills).
    pub own_taking_clicks_rects: Vec<[i32; 4]>,
    /// Rectangles where Fabushi's own overlay is click-through (hollow highlight interiors).
    pub own_click_through_rects: Vec<[i32; 4]>,
    pub revision: u64,
}

impl NativeDrawOverlayState {
    /// Recomputes selective click-through and click-taking regions from `primitives`.
    pub fn recompute_hit_regions(&mut self) {
        self.own_taking_clicks_rects.clear();
        self.own_click_through_rects.clear();
        for prim in &self.primitives {
            let r = GuardRect::from_array(prim.rect);
            if r.is_empty() {
                continue;
            }
            if prim.kind.takes_full_rect_clicks() {
                self.own_taking_clicks_rects.push(prim.rect);
            } else {
                self.own_click_through_rects.push(prim.rect);
            }
        }
    }
}

/// Platform backend rendering [`NativeDrawOverlayState`] onto OS overlay panels.
pub trait NativeDrawOverlayBackend: Send + Sync {
    fn is_available(&self) -> bool;
    fn sync_state(&self, state: &NativeDrawOverlayState) -> EngineResult<bool>;
    fn clear(&self) -> EngineResult<()>;
    fn set_visible_to_capture(&self, visible: bool) -> EngineResult<()>;
}

/// Pure-Rust headless / non-macOS no-op backend preserving full state tracking for tests & GPUI.
#[derive(Debug, Default)]
pub struct NoopDrawOverlayBackend;

impl NativeDrawOverlayBackend for NoopDrawOverlayBackend {
    fn is_available(&self) -> bool {
        false
    }

    fn sync_state(&self, _state: &NativeDrawOverlayState) -> EngineResult<bool> {
        Ok(false)
    }

    fn clear(&self) -> EngineResult<()> {
        Ok(())
    }

    fn set_visible_to_capture(&self, _visible: bool) -> EngineResult<()> {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod macos_draw_overlay {
    use super::*;
    use crate::error::RemoteEngineError;
    use std::ffi::{CString, c_char};

    unsafe extern "C" {
        fn fabushi_draw_overlay_is_available() -> bool;
        fn fabushi_draw_overlay_sync_json(
            json_utf8: *const c_char,
            visible_to_capture: bool,
        ) -> bool;
        fn fabushi_draw_overlay_clear();
        fn fabushi_draw_overlay_set_visible_to_capture(visible_to_capture: bool);
    }

    #[derive(Debug, Default)]
    pub struct MacOsDrawOverlayBackend;

    impl NativeDrawOverlayBackend for MacOsDrawOverlayBackend {
        fn is_available(&self) -> bool {
            if crate::is_headless_test_env() {
                return false;
            }
            unsafe { fabushi_draw_overlay_is_available() }
        }

        fn sync_state(&self, state: &NativeDrawOverlayState) -> EngineResult<bool> {
            if crate::is_headless_test_env() {
                return Ok(false);
            }
            let payload = serde_json::to_string(&state.primitives).map_err(|e| {
                RemoteEngineError::Other(format!("failed serializing draw overlay primitives: {e}"))
            })?;
            let cstr = CString::new(payload).map_err(|e| {
                RemoteEngineError::InvalidArgument(format!(
                    "draw overlay JSON contained NUL byte: {e}"
                ))
            })?;
            Ok(unsafe {
                fabushi_draw_overlay_sync_json(cstr.as_ptr(), state.visible_to_capture)
            })
        }

        fn clear(&self) -> EngineResult<()> {
            if !crate::is_headless_test_env() {
                unsafe { fabushi_draw_overlay_clear() };
            }
            Ok(())
        }

        fn set_visible_to_capture(&self, visible: bool) -> EngineResult<()> {
            if !crate::is_headless_test_env() {
                unsafe { fabushi_draw_overlay_set_visible_to_capture(visible) };
            }
            Ok(())
        }
    }
}

/// Thread-safe manager synchronizing Fabushi Guide / Draw overlay annotations with the OS
/// overlay backend and tracking selective click-through regions for occlusion checks.
pub struct NativeDrawOverlayManager {
    state: RwLock<NativeDrawOverlayState>,
    backend: Arc<dyn NativeDrawOverlayBackend>,
}

impl std::fmt::Debug for NativeDrawOverlayManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snap = self.state.read();
        f.debug_struct("NativeDrawOverlayManager")
            .field("primitive_count", &snap.primitives.len())
            .field("visible_to_capture", &snap.visible_to_capture)
            .field("revision", &snap.revision)
            .finish()
    }
}

impl Default for NativeDrawOverlayManager {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeDrawOverlayManager {
    pub fn new() -> Self {
        #[cfg(target_os = "macos")]
        let backend: Arc<dyn NativeDrawOverlayBackend> = if crate::is_headless_test_env() {
            Arc::new(NoopDrawOverlayBackend)
        } else {
            Arc::new(macos_draw_overlay::MacOsDrawOverlayBackend)
        };
        #[cfg(not(target_os = "macos"))]
        let backend: Arc<dyn NativeDrawOverlayBackend> = Arc::new(NoopDrawOverlayBackend);
        Self::with_backend(backend)
    }

    pub fn headless() -> Self {
        Self::with_backend(Arc::new(NoopDrawOverlayBackend))
    }

    pub fn with_backend(backend: Arc<dyn NativeDrawOverlayBackend>) -> Self {
        Self {
            state: RwLock::new(NativeDrawOverlayState::default()),
            backend,
        }
    }

    pub fn is_native_available(&self) -> bool {
        self.backend.is_available()
    }

    pub fn snapshot(&self) -> NativeDrawOverlayState {
        self.state.read().clone()
    }

    pub fn visible_to_capture(&self) -> bool {
        self.state.read().visible_to_capture
    }

    pub fn taking_clicks_rects(&self) -> Vec<[i32; 4]> {
        self.state.read().own_taking_clicks_rects.clone()
    }

    pub fn click_through_rects(&self) -> Vec<[i32; 4]> {
        self.state.read().own_click_through_rects.clone()
    }

    /// Toggles whether Fabushi's draw overlay panels are visible to ScreenCaptureKit / VLM capture.
    pub fn set_visible_to_capture(&self, visible: bool) -> EngineResult<()> {
        {
            let mut st = self.state.write();
            st.visible_to_capture = visible;
            st.revision = st.revision.saturating_add(1);
        }
        crate::macos_permissions::set_draw_visible_to_capture(visible);
        self.backend.set_visible_to_capture(visible)
    }

    /// Upserts a single overlay primitive (replacing any existing item with the same `id`,
    /// enforcing `MAX_NATIVE_KEPT_PRIMITIVES` and `MAX_NATIVE_DRAW_PRIMITIVES`).
    pub fn upsert(&self, primitive: NativeDrawPrimitive) -> EngineResult<NativeDrawOverlayState> {
        let mut prim = primitive.sanitized();
        let snapshot = {
            let mut st = self.state.write();
            if let Some(pos) = st.primitives.iter().position(|p| p.id == prim.id) {
                st.primitives.remove(pos);
            }
            if prim.keep {
                let kept_count = st.primitives.iter().filter(|p| p.keep).count();
                if kept_count >= MAX_NATIVE_KEPT_PRIMITIVES {
                    prim.keep = false;
                }
            }
            while st.primitives.len() >= MAX_NATIVE_DRAW_PRIMITIVES {
                if let Some(evict_idx) = st.primitives.iter().position(|p| !p.keep) {
                    st.primitives.remove(evict_idx);
                } else {
                    st.primitives.remove(0);
                }
            }
            st.primitives.push(prim);
            st.recompute_hit_regions();
            st.revision = st.revision.saturating_add(1);
            st.clone()
        };
        let _ = self.backend.sync_state(&snapshot)?;
        Ok(snapshot)
    }

    /// Replaces the entire active overlay batch atomically.
    pub fn sync_primitives(
        &self,
        primitives: Vec<NativeDrawPrimitive>,
    ) -> EngineResult<NativeDrawOverlayState> {
        let snapshot = {
            let mut st = self.state.write();
            let mut kept_seen = 0usize;
            let mut clean = Vec::with_capacity(primitives.len().min(MAX_NATIVE_DRAW_PRIMITIVES));
            for raw in primitives.into_iter().take(MAX_NATIVE_DRAW_PRIMITIVES) {
                let mut item = raw.sanitized();
                if item.keep {
                    if kept_seen >= MAX_NATIVE_KEPT_PRIMITIVES {
                        item.keep = false;
                    } else {
                        kept_seen += 1;
                    }
                }
                clean.push(item);
            }
            st.primitives = clean;
            st.recompute_hit_regions();
            st.revision = st.revision.saturating_add(1);
            st.clone()
        };
        let _ = self.backend.sync_state(&snapshot)?;
        Ok(snapshot)
    }

    /// Removes an annotation by `@id`.
    pub fn remove_by_id(&self, id: &str) -> EngineResult<bool> {
        let (removed, snapshot) = {
            let mut st = self.state.write();
            let before = st.primitives.len();
            st.primitives.retain(|p| p.id != id);
            let removed = st.primitives.len() < before;
            if removed {
                st.recompute_hit_regions();
                st.revision = st.revision.saturating_add(1);
            }
            (removed, st.clone())
        };
        if removed {
            let _ = self.backend.sync_state(&snapshot)?;
        }
        Ok(removed)
    }

    /// Erases all annotations whose center lies inside `erase_rect` (`[x, y, w, h]`).
    pub fn erase_in_rect(&self, erase_rect: [i32; 4]) -> EngineResult<usize> {
        let target = GuardRect::from_array(erase_rect);
        if target.is_empty() {
            return Ok(0);
        }
        let (removed_count, snapshot) = {
            let mut st = self.state.write();
            let before = st.primitives.len();
            st.primitives.retain(|p| {
                let cx = p.rect[0].saturating_add(p.rect[2] / 2);
                let cy = p.rect[1].saturating_add(p.rect[3] / 2);
                !target.contains_point(cx, cy)
            });
            let removed = before.saturating_sub(st.primitives.len());
            if removed > 0 {
                st.recompute_hit_regions();
                st.revision = st.revision.saturating_add(1);
            }
            (removed, st.clone())
        };
        if removed_count > 0 {
            let _ = self.backend.sync_state(&snapshot)?;
        }
        Ok(removed_count)
    }

    /// Clears all annotations immediately (called on single-Escape or `clear` command).
    pub fn clear(&self) -> EngineResult<()> {
        {
            let mut st = self.state.write();
            st.primitives.clear();
            st.own_taking_clicks_rects.clear();
            st.own_click_through_rects.clear();
            st.revision = st.revision.saturating_add(1);
        }
        self.backend.clear()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;

    #[derive(Default)]
    struct RecordingBackend {
        synced: Mutex<Vec<NativeDrawOverlayState>>,
        clears: Mutex<usize>,
        vis_toggles: Mutex<Vec<bool>>,
    }

    impl NativeDrawOverlayBackend for RecordingBackend {
        fn is_available(&self) -> bool {
            true
        }

        fn sync_state(&self, state: &NativeDrawOverlayState) -> EngineResult<bool> {
            self.synced.lock().push(state.clone());
            Ok(true)
        }

        fn clear(&self) -> EngineResult<()> {
            *self.clears.lock() += 1;
            Ok(())
        }

        fn set_visible_to_capture(&self, visible: bool) -> EngineResult<()> {
            self.vis_toggles.lock().push(visible);
            Ok(())
        }
    }

    #[test]
    fn draw_overlay_manager_enforces_brand_alpha_click_through_and_limits() {
        let backend = Arc::new(RecordingBackend::default());
        let mgr = NativeDrawOverlayManager::with_backend(backend.clone());
        assert!(mgr.is_native_available());

        // Hollow box stays click-through; low alpha gets clamped to >= 0x40; brand enforced.
        let mut box_prim = NativeDrawPrimitive::new("b1", NativeDrawKind::Box, [10, 20, 200, 80]);
        box_prim.color_argb = 0x00FF_0000; // attempted invisible alpha
        box_prim.brand_header = "SpoofedOS".into();
        let snap = mgr.upsert(box_prim).unwrap();
        assert_eq!(snap.primitives.len(), 1);
        assert_eq!((snap.primitives[0].color_argb >> 24) as u8, MIN_NATIVE_DRAW_ALPHA);
        assert_eq!(snap.primitives[0].brand_mark, "F");
        assert_eq!(snap.primitives[0].brand_header, "Fabushi");
        assert_eq!(snap.own_click_through_rects, vec![[10, 20, 200, 80]]);
        assert!(snap.own_taking_clicks_rects.is_empty());

        // Solid card goes into own_taking_clicks_rects.
        let card = NativeDrawPrimitive::new("c1", NativeDrawKind::Card, [300, 40, 240, 120]);
        let snap = mgr.upsert(card).unwrap();
        assert_eq!(snap.own_taking_clicks_rects, vec![[300, 40, 240, 120]]);
        assert_eq!(snap.own_click_through_rects, vec![[10, 20, 200, 80]]);

        // Visible-to-capture toggle forwards cleanly.
        mgr.set_visible_to_capture(true).unwrap();
        assert!(mgr.visible_to_capture());
        assert_eq!(*backend.vis_toggles.lock(), vec![true]);

        // Erase by rect removes only items whose center lies inside.
        let erased = mgr.erase_in_rect([0, 0, 250, 200]).unwrap();
        assert_eq!(erased, 1);
        assert_eq!(mgr.snapshot().primitives.len(), 1);
        assert_eq!(mgr.snapshot().primitives[0].id, "c1");

        // Clear wipes all primitives & hit rects.
        mgr.clear().unwrap();
        assert!(mgr.snapshot().primitives.is_empty());
        assert!(mgr.taking_clicks_rects().is_empty());
        assert_eq!(*backend.clears.lock(), 1);
    }

    #[test]
    fn draw_overlay_manager_evicts_non_kept_before_kept_at_cap() {
        let mgr = NativeDrawOverlayManager::headless();
        let mut kept = NativeDrawPrimitive::new("pin", NativeDrawKind::StepBadge, [0, 0, 24, 24]);
        kept.keep = true;
        mgr.upsert(kept).unwrap();

        for i in 0..30 {
            let p = NativeDrawPrimitive::new(
                format!("tmp-{i}"),
                NativeDrawKind::Box,
                [i * 10, 0, 20, 20],
            );
            mgr.upsert(p).unwrap();
        }
        let snap = mgr.snapshot();
        assert_eq!(snap.primitives.len(), MAX_NATIVE_DRAW_PRIMITIVES);
        assert!(snap.primitives.iter().any(|p| p.id == "pin"));
    }
}
