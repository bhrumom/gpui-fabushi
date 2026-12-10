//! Transparent per-session HiDPI / downscale coordinate mapping and one-use `capture_id`
//! freshness binding for window and desktop screenshots.
//!
//! When a screenshot is downscaled (e.g., 2x Retina `2560x1600` -> `1280x800` delivered JPEG)
//! or cropped (`crop_bounds`), this registry records the exact `(logical_w, logical_h,
//! image_width, image_height, scale_factor, crop_bounds)` for the calling session and mints
//! a one-use `capture_id` (`cap_<8hex>`). Subsequent pixel actions referencing `capture_id`
//! or specifying `coord_space = "image" | "normalized_1000" | "logical"` are transparently
//! mapped back to exact OS logical coordinates, preventing HiDPI overshoot and stale-frame clicks.

use crate::error::{EngineResult, RemoteEngineError};
use gpui_telegram_proto::ActionTarget;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

/// Default TTL for one-use `capture_id` pixel-action bindings (60 seconds).
pub const CAPTURE_ID_TTL_MS: i64 = 60_000;
/// Maximum retained capture records per session before evicting the oldest.
pub const MAX_CAPTURES_PER_SESSION: usize = 32;
/// Maximum tracked sessions before evicting the stalest session.
pub const MAX_TRACKED_CAPTURE_SESSIONS: usize = 128;

/// Normalized target key used to match a capture record against a subsequent action target.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CaptureTargetKey {
    Window { pid: u32, window_id: u64 },
    Desktop { display_id: String },
}

impl CaptureTargetKey {
    pub fn from_action_target(target: &ActionTarget) -> Self {
        match target {
            ActionTarget::Window { pid, window_id } => Self::Window {
                pid: *pid,
                window_id: *window_id,
            },
            ActionTarget::Desktop { display_id } => Self::Desktop {
                display_id: display_id.trim().to_ascii_lowercase(),
            },
        }
    }
}

/// Supported coordinate spaces accepted by CUA pointer actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CoordinateSpace {
    /// OS logical points (window-local for `Window` targets, display-local for `Desktop`).
    #[default]
    Logical,
    /// Delivered screenshot pixel coordinates (`0..image_width`, `0..image_height`).
    Image,
    /// Normalized `0..=1000` coordinate grid (e.g. Gemini / Qwen-VL / UI-TARS).
    Normalized1000,
}

impl CoordinateSpace {
    pub fn parse_opt(raw: Option<&str>) -> EngineResult<Option<Self>> {
        let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        match val.to_ascii_lowercase().as_str() {
            "logical" | "points" | "pt" | "os" => Ok(Some(Self::Logical)),
            "image" | "screenshot" | "pixels" | "px" | "image_px" => Ok(Some(Self::Image)),
            "normalized_1000" | "norm1000" | "0_1000" | "0..1000" | "1000" => {
                Ok(Some(Self::Normalized1000))
            }
            other => Err(RemoteEngineError::InvalidArgument(format!(
                "unsupported coord_space '{other}': expected 'logical', 'image', or 'normalized_1000'"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Logical => "logical",
            Self::Image => "image",
            Self::Normalized1000 => "normalized_1000",
        }
    }
}

/// Geometry and freshness metadata recorded for a single captured screenshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureGeometryRecord {
    pub capture_id: String,
    pub session_id: String,
    pub target: CaptureTargetKey,
    pub logical_width: u32,
    pub logical_height: u32,
    pub image_width: u32,
    pub image_height: u32,
    pub scale_factor: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_bounds: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_bounds: Option<[i32; 4]>,
    pub captured_at_ms: i64,
    pub consumed: bool,
}

impl CaptureGeometryRecord {
    /// Horizontal multiplier from delivered image pixels to logical coordinates.
    pub fn image_to_logical_scale_x(&self) -> f64 {
        let base_w = self
            .crop_bounds
            .map(|c| c[2].max(1) as u32)
            .unwrap_or(self.logical_width.max(1));
        f64::from(base_w) / f64::from(self.image_width.max(1))
    }

    /// Vertical multiplier from delivered image pixels to logical coordinates.
    pub fn image_to_logical_scale_y(&self) -> f64 {
        let base_h = self
            .crop_bounds
            .map(|c| c[3].max(1) as u32)
            .unwrap_or(self.logical_height.max(1));
        f64::from(base_h) / f64::from(self.image_height.max(1))
    }

    /// Maps `(x, y)` in `space` into logical target coordinates (window-local or display-local).
    pub fn map_to_logical(&self, space: CoordinateSpace, x: i32, y: i32) -> (i32, i32) {
        let logical_w = self.logical_width.max(1);
        let logical_h = self.logical_height.max(1);
        match space {
            CoordinateSpace::Logical => {
                if let Some([cx, cy, cw, ch]) = self.crop_bounds {
                    // When crop_bounds is active and caller passes crop-relative coords inside
                    // the crop image dimensions, project into window-local logical coordinates.
                    if x >= 0
                        && y >= 0
                        && x <= self.image_width as i32
                        && y <= self.image_height as i32
                        && (cx > 0 || cy > 0)
                    {
                        let nx = f64::from(x) / f64::from(self.image_width.max(1));
                        let ny = f64::from(y) / f64::from(self.image_height.max(1));
                        return (
                            cx.saturating_add((nx * f64::from(cw.max(1))).round() as i32),
                            cy.saturating_add((ny * f64::from(ch.max(1))).round() as i32),
                        );
                    }
                }
                (x, y)
            }
            CoordinateSpace::Image => {
                let offset = self.crop_bounds.map(|c| (c[0], c[1])).unwrap_or((0, 0));
                let lx = offset.0.saturating_add(
                    (f64::from(x) * self.image_to_logical_scale_x()).round() as i32,
                );
                let ly = offset.1.saturating_add(
                    (f64::from(y) * self.image_to_logical_scale_y()).round() as i32,
                );
                (lx, ly)
            }
            CoordinateSpace::Normalized1000 => {
                let nx = (f64::from(x.clamp(0, 1000))) / 1000.0;
                let ny = (f64::from(y.clamp(0, 1000))) / 1000.0;
                if let Some([cx, cy, cw, ch]) = self.crop_bounds {
                    let lx = cx.saturating_add((nx * f64::from(cw.max(1))).round() as i32);
                    let ly = cy.saturating_add((ny * f64::from(ch.max(1))).round() as i32);
                    (lx, ly)
                } else {
                    let lx = (nx * f64::from(logical_w)).round() as i32;
                    let ly = (ny * f64::from(logical_h)).round() as i32;
                    (lx, ly)
                }
            }
        }
    }
}

/// Request payload for registering a newly captured frame in [`SessionCaptureScaleRegistry`].
#[derive(Debug, Clone)]
pub struct RegisterCaptureRequest {
    pub session_id: String,
    pub target: CaptureTargetKey,
    pub logical_width: u32,
    pub logical_height: u32,
    pub image_width: u32,
    pub image_height: u32,
    pub scale_factor: f32,
    pub window_bounds: Option<[i32; 4]>,
    pub crop_bounds: Option<[i32; 4]>,
}

#[derive(Debug, Default)]
struct RegistryInner {
    /// Per-session bounded capture history (oldest front, newest back).
    by_session: HashMap<String, VecDeque<CaptureGeometryRecord>>,
    /// Session last-touched timestamp (ms) for bounded session eviction.
    touched_ms: HashMap<String, i64>,
}

/// Session-scoped capture geometry registry supporting transparent HiDPI coordinate scaling
/// and atomic one-use `capture_id` admission.
#[derive(Debug)]
pub struct SessionCaptureScaleRegistry {
    next_seq: AtomicU64,
    ttl_ms: i64,
    inner: RwLock<RegistryInner>,
}

impl Default for SessionCaptureScaleRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionCaptureScaleRegistry {
    pub fn new() -> Self {
        Self::with_ttl_ms(CAPTURE_ID_TTL_MS)
    }

    pub fn with_ttl_ms(ttl_ms: i64) -> Self {
        Self {
            next_seq: AtomicU64::new(1),
            ttl_ms: ttl_ms.max(1_000),
            inner: RwLock::new(RegistryInner::default()),
        }
    }

    /// Registers a capture for `req.session_id`, returning its newly minted `capture_id` record.
    pub fn register_capture(&self, req: RegisterCaptureRequest) -> CaptureGeometryRecord {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.register_capture_at(req, now_ms)
    }

    pub fn register_capture_at(
        &self,
        req: RegisterCaptureRequest,
        now_ms: i64,
    ) -> CaptureGeometryRecord {
        let sid = {
            let trimmed = req.session_id.trim();
            if trimmed.is_empty() {
                "default".to_string()
            } else {
                trimmed.to_string()
            }
        };
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let capture_id = format!("cap_{seq:08x}");
        let logical_w = req.logical_width.max(1);
        let logical_h = req.logical_height.max(1);
        let image_w = req.image_width.max(1);
        let image_h = req.image_height.max(1);
        let scale = if req.scale_factor.is_finite() && req.scale_factor > 0.0 {
            req.scale_factor
        } else {
            1.0
        };

        let record = CaptureGeometryRecord {
            capture_id,
            session_id: sid.clone(),
            target: req.target,
            logical_width: logical_w,
            logical_height: logical_h,
            image_width: image_w,
            image_height: image_h,
            scale_factor: scale,
            window_bounds: req.window_bounds,
            crop_bounds: req.crop_bounds,
            captured_at_ms: now_ms,
            consumed: false,
        };

        let mut guard = self.inner.write();
        if !guard.by_session.contains_key(&sid)
            && guard.by_session.len() >= MAX_TRACKED_CAPTURE_SESSIONS
        {
            if let Some(oldest_sid) = guard
                .touched_ms
                .iter()
                .min_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)))
                .map(|(k, _)| k.clone())
            {
                guard.touched_ms.remove(&oldest_sid);
                guard.by_session.remove(&oldest_sid);
            }
        }
        guard.touched_ms.insert(sid.clone(), now_ms);
        let queue = guard.by_session.entry(sid).or_default();
        while queue.len() >= MAX_CAPTURES_PER_SESSION {
            queue.pop_front();
        }
        queue.push_back(record.clone());
        record
    }

    /// Atomically validates and consumes a one-use `capture_id` before native action dispatch.
    ///
    /// Enforces:
    /// - Valid format (`cap_<hex>`)
    /// - Ownership by `session_id`
    /// - Target match (`Window` pid/window_id or `Desktop` display_id)
    /// - TTL freshness (`<= ttl_ms`)
    /// - Single-use consumption (prevents replaying clicks from a stale frame)
    pub fn consume_capture_id(
        &self,
        session_id: &str,
        capture_id: &str,
        target: &ActionTarget,
    ) -> EngineResult<CaptureGeometryRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.consume_capture_id_at(session_id, capture_id, target, now_ms)
    }

    pub fn consume_capture_id_at(
        &self,
        session_id: &str,
        capture_id: &str,
        target: &ActionTarget,
        now_ms: i64,
    ) -> EngineResult<CaptureGeometryRecord> {
        let cid = capture_id.trim();
        if !cid.starts_with("cap_") || cid.len() < 8 {
            return Err(RemoteEngineError::background_refusal(
                "capture_id_invalid",
                format!("invalid capture_id '{cid}': expected format 'cap_<hex>'"),
                None,
            ));
        }
        let sid = {
            let trimmed = session_id.trim();
            if trimmed.is_empty() {
                "default"
            } else {
                trimmed
            }
        };
        let expected_target = CaptureTargetKey::from_action_target(target);

        let mut guard = self.inner.write();
        let Some(queue) = guard.by_session.get_mut(sid) else {
            return Err(RemoteEngineError::background_refusal(
                "capture_not_found",
                format!("capture_id '{cid}' not found in session '{sid}'; capture fresh state first"),
                None,
            ));
        };
        let Some(rec) = queue.iter_mut().rev().find(|r| r.capture_id == cid) else {
            return Err(RemoteEngineError::background_refusal(
                "capture_not_found",
                format!("capture_id '{cid}' not found in session '{sid}'; capture fresh state first"),
                None,
            ));
        };
        if rec.consumed {
            return Err(RemoteEngineError::background_refusal(
                "capture_expired",
                format!(
                    "capture_id '{cid}' was already consumed by an earlier action; take a fresh screenshot before acting again"
                ),
                None,
            ));
        }
        if now_ms.saturating_sub(rec.captured_at_ms) > self.ttl_ms {
            rec.consumed = true;
            return Err(RemoteEngineError::background_refusal(
                "capture_expired",
                format!("capture_id '{cid}' expired; take a fresh screenshot before acting"),
                None,
            ));
        }
        if rec.target != expected_target {
            return Err(RemoteEngineError::background_refusal(
                "capture_target_mismatch",
                format!(
                    "capture_id '{cid}' was captured for {:?}, which does not match target {:?}",
                    rec.target, expected_target
                ),
                None,
            ));
        }
        rec.consumed = true;
        Ok(rec.clone())
    }

    /// Returns the most recent capture geometry for `(session_id, target)` without consuming it.
    pub fn latest_geometry(
        &self,
        session_id: &str,
        target: &ActionTarget,
    ) -> Option<CaptureGeometryRecord> {
        let sid = {
            let trimmed = session_id.trim();
            if trimmed.is_empty() {
                "default"
            } else {
                trimmed
            }
        };
        let key = CaptureTargetKey::from_action_target(target);
        let guard = self.inner.read();
        guard
            .by_session
            .get(sid)
            .and_then(|queue| queue.iter().rev().find(|r| r.target == key).cloned())
    }

    /// Clears all capture geometry entries belonging to `session_id`.
    pub fn clear_session(&self, session_id: &str) {
        let sid = session_id.trim();
        let mut guard = self.inner.write();
        guard.by_session.remove(sid);
        guard.touched_ms.remove(sid);
    }

    /// Clears all capture geometry entries across all sessions.
    pub fn clear_all(&self) {
        let mut guard = self.inner.write();
        guard.by_session.clear();
        guard.touched_ms.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscaled_image_and_normalized_1000_coordinates_map_accurately() {
        let reg = SessionCaptureScaleRegistry::new();
        let target = ActionTarget::Window {
            pid: 42,
            window_id: 99,
        };
        let rec = reg.register_capture_at(
            RegisterCaptureRequest {
                session_id: "sess-1".to_string(),
                target: CaptureTargetKey::from_action_target(&target),
                logical_width: 900,
                logical_height: 700,
                image_width: 1280,
                image_height: 996,
                scale_factor: 2.0,
                window_bounds: Some([100, 50, 900, 700]),
                crop_bounds: None,
            },
            1_000,
        );

        // Center of delivered 1280x996 image -> center of 900x700 logical window.
        let (lx, ly) = rec.map_to_logical(CoordinateSpace::Image, 640, 498);
        assert_eq!((lx, ly), (450, 350));

        // Normalized 0..1000 center (500, 500) -> (450, 350).
        let (nx, ny) = rec.map_to_logical(CoordinateSpace::Normalized1000, 500, 500);
        assert_eq!((nx, ny), (450, 350));

        // Logical passthrough stays unchanged.
        assert_eq!(rec.map_to_logical(CoordinateSpace::Logical, 123, 456), (123, 456));
    }

    #[test]
    fn capture_id_is_single_use_and_validates_target_and_ttl() {
        let reg = SessionCaptureScaleRegistry::with_ttl_ms(10_000);
        let win = ActionTarget::Window {
            pid: 10,
            window_id: 20,
        };
        let other_win = ActionTarget::Window {
            pid: 10,
            window_id: 21,
        };
        let rec = reg.register_capture_at(
            RegisterCaptureRequest {
                session_id: "s1".to_string(),
                target: CaptureTargetKey::from_action_target(&win),
                logical_width: 800,
                logical_height: 600,
                image_width: 800,
                image_height: 600,
                scale_factor: 2.0,
                window_bounds: Some([0, 0, 800, 600]),
                crop_bounds: None,
            },
            1_000,
        );

        // Wrong target refuses without consuming.
        let mismatch = reg.consume_capture_id_at("s1", &rec.capture_id, &other_win, 2_000);
        assert_eq!(
            mismatch.unwrap_err().refusal_code(),
            Some("capture_target_mismatch")
        );

        // First valid consumption succeeds.
        let consumed = reg
            .consume_capture_id_at("s1", &rec.capture_id, &win, 2_500)
            .expect("first consume succeeds");
        assert!(consumed.consumed);

        // Second reuse refuses with capture_expired.
        let reuse = reg.consume_capture_id_at("s1", &rec.capture_id, &win, 2_600);
        assert_eq!(reuse.unwrap_err().refusal_code(), Some("capture_expired"));
    }
}
