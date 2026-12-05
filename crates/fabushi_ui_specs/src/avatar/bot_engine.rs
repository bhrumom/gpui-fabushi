//! Pure-Rust `BloubBotEngine` state machine and `departFige` mid-morph evaluator.

use crate::contracts::{BloubExpression, BloubParametricState, BloubShape, EngineShapeId};

use super::bot_engine_eval::{ExprWeight, ShapeWeight, blend_raw_pose, eval_state_raw_pose};
use super::bot_engine_pose::*;
use super::eyefit_data::{
    DecalageOffset, ExpressionDef, GazeAngles, blend_expression, compose_eye_transforms,
    expression_def,
};
use super::eyefit_fit::{
    decalage_for, decalage_for_custom_face, fit_eyes_zero_clipping, verify_eyes_zero_clipping,
};
use super::silhouettes::{RAYON, bloub_to_engine_shape, engine_shape_radii, silhouette_svg_path};

pub struct BloubBotEngine {
    cur_shape: EngineShapeId,
    shape_prev_radii: Option<[f64; 64]>,
    shape_depart: Vec<ShapeWeight>,
    shape_at: f64,

    cur_expr: ExpressionDef,
    cur_expr_custom: bool,
    expr_prev: Option<ExpressionDef>,
    expr_depart: Vec<ExprWeight>,
    expr_at: f64,

    cur_state: BloubParametricState,
    prev_state: Option<BloubParametricState>,
    t_cur: f64,
    t_prev: f64,
    pose_phase: f64,
    prev_pose_phase: f64,
    depart_fige: Option<RawPose>,
    decalage_fige: Option<DecalageOffset>,
    blink_at: f64,

    look_cur: LookOverride,
    look_prev: Option<LookOverride>,
    look_at: f64,
    look_morph: f64,
    pointer_active: bool,
    follow_start: Option<f64>,

    eye_scale: f64,
    initial_phase: f64,
    decalage_disabled: bool,
}

impl BloubBotEngine {
    /// Creates a new `BloubBotEngine` at rest in `(shape, expr, state)`.
    pub fn new(shape: EngineShapeId, expr: BloubExpression, state: BloubParametricState) -> Self {
        Self {
            cur_shape: shape,
            shape_prev_radii: None,
            shape_depart: Vec::new(),
            shape_at: f64::NEG_INFINITY,

            cur_expr: expression_def(expr),
            cur_expr_custom: false,
            expr_prev: None,
            expr_depart: Vec::new(),
            expr_at: f64::NEG_INFINITY,

            cur_state: state,
            prev_state: None,
            t_cur: f64::NEG_INFINITY,
            t_prev: f64::NEG_INFINITY,
            pose_phase: 0.0,
            prev_pose_phase: 0.0,
            depart_fige: None,
            decalage_fige: None,
            blink_at: f64::NEG_INFINITY,

            look_cur: LookOverride::REST,
            look_prev: None,
            look_at: f64::NEG_INFINITY,
            look_morph: LOOK_MORPH_SEC,
            pointer_active: false,
            follow_start: None,

            eye_scale: 1.0,
            initial_phase: 0.0,
            decalage_disabled: false,
        }
    }

    #[inline]
    pub fn from_bloub_shape(
        shape: BloubShape,
        expr: BloubExpression,
        state: BloubParametricState,
    ) -> Self {
        Self::new(bloub_to_engine_shape(shape), expr, state)
    }

    #[inline]
    pub fn with_eye_scale(mut self, eye_scale: f64) -> Self {
        self.set_eye_scale(eye_scale);
        self
    }

    #[inline]
    pub fn set_eye_scale(&mut self, eye_scale: f64) {
        if eye_scale.is_finite() && eye_scale > 0.0 {
            self.eye_scale = eye_scale;
        }
    }

    #[inline]
    pub fn with_initial_phase(mut self, phase_sec: f64) -> Self {
        self.set_initial_phase(phase_sec);
        self
    }

    #[inline]
    pub fn set_initial_phase(&mut self, phase_sec: f64) {
        if phase_sec.is_finite() && phase_sec >= 0.0 {
            self.initial_phase = phase_sec;
        }
    }

    #[inline]
    pub const fn shape(&self) -> EngineShapeId {
        self.cur_shape
    }

    #[inline]
    pub const fn expression(&self) -> BloubExpression {
        self.cur_expr.id
    }

    #[inline]
    pub const fn state(&self) -> BloubParametricState {
        self.cur_state
    }

    /// Transitions to `next` silhouette over `0.45`s (`easeOutQuint`) with mid-morph continuity.
    pub fn set_shape(&mut self, next: EngineShapeId, now_sec: f64) {
        if next == self.cur_shape {
            return;
        }
        let cur_radii = self.shape_radii_at(now_sec);
        let r = (now_sec - self.shape_at) / SHAPE_MORPH_SEC;
        if self.shape_prev_radii.is_some() && (0.0..1.0).contains(&r) {
            let e = ease_out_quint(r.clamp(0.0, 1.0));
            for w in &mut self.shape_depart {
                w.poids *= 1.0 - e;
            }
            self.shape_depart.retain(|w| w.poids > 1e-9);
            self.shape_depart.push(ShapeWeight {
                shape: self.cur_shape,
                poids: e,
            });
        } else {
            self.shape_depart.clear();
            self.shape_depart.push(ShapeWeight {
                shape: self.cur_shape,
                poids: 1.0,
            });
        }
        self.shape_prev_radii = Some(cur_radii);
        self.cur_shape = next;
        self.shape_at = now_sec;
    }

    /// Transitions to `next` expression over `0.45`s (`easeOutQuint`) with `expr_depart` continuity.
    pub fn set_expression(&mut self, next: BloubExpression, now_sec: f64) {
        if !self.cur_expr_custom && self.cur_expr.id == next {
            return;
        }
        self.apply_expression_transition(expression_def(next), false, now_sec);
    }

    #[inline]
    pub fn set_decalage_disabled(&mut self, disabled: bool) {
        self.decalage_disabled = disabled;
    }

    /// Sets a custom `ExpressionDef` immediately without a morph transition (for initial construction).
    pub fn set_expression_def_immediate(&mut self, face: ExpressionDef) {
        self.cur_expr = face;
        self.cur_expr_custom = true;
        self.expr_prev = None;
        self.expr_depart.clear();
        self.expr_at = f64::NEG_INFINITY;
    }

    /// Transitions to a custom `ExpressionDef` (e.g. `PlushFeltRenderer` `ASLEEP_FACE`/`FAILED_FACE`).
    pub fn set_expression_def(&mut self, face: ExpressionDef, now_sec: f64) {
        if self.cur_expr == face && self.cur_expr_custom {
            return;
        }
        self.apply_expression_transition(face, true, now_sec);
    }

    fn apply_expression_transition(&mut self, next: ExpressionDef, custom: bool, now_sec: f64) {
        let cur_face = self.expression_at(now_sec);
        let r = (now_sec - self.expr_at) / SHAPE_MORPH_SEC;
        if self.expr_prev.is_some() && (0.0..1.0).contains(&r) {
            let e = ease_out_quint(r.clamp(0.0, 1.0));
            for w in &mut self.expr_depart {
                w.poids *= 1.0 - e;
            }
            self.expr_depart.retain(|w| w.poids > 1e-9);
            self.expr_depart.push(ExprWeight {
                face: self.cur_expr,
                custom: self.cur_expr_custom,
                poids: e,
            });
        } else {
            self.expr_depart.clear();
            self.expr_depart.push(ExprWeight {
                face: self.cur_expr,
                custom: self.cur_expr_custom,
                poids: 1.0,
            });
        }
        self.expr_prev = Some(cur_face);
        self.cur_expr = next;
        self.cur_expr_custom = custom;
        self.expr_at = now_sec;
    }

    /// Transitions to `next` state, freezing `depart_fige` + `decalage_fige` on mid-morph interruption.
    pub fn set_state(&mut self, next: BloubParametricState, now_sec: f64, phase: f64) {
        if next == self.cur_state {
            return;
        }
        let cur_meta = state_meta(self.cur_state);
        let interrupted = self.prev_state.is_some() && (now_sec - self.t_cur) < cur_meta.morph;
        self.depart_fige = if interrupted {
            Some(self.pose_composee(now_sec))
        } else {
            None
        };
        self.decalage_fige = if interrupted {
            Some(self.decalage_compose(now_sec))
        } else {
            None
        };

        self.prev_state = Some(self.cur_state);
        self.t_prev = self.t_cur;
        self.prev_pose_phase = self.pose_phase;
        self.pose_phase = if phase.is_finite() { phase } else { 0.0 };
        self.cur_state = next;
        self.t_cur = now_sec;

        if state_meta(next).blink_in {
            self.blink_at = now_sec;
        }
        if !state_meta(next).base_face && self.pointer_active {
            self.pointer_active = false;
            self.follow_start = None;
            self.set_look_override(None, now_sec, TURN_TIME_SEC);
        }
    }

    /// Updates pointer gaze (`Mouse`/`Pen` -> `pointer=true, wander=0.0`; `Touch` -> `pointer=false, wander=1.0`).
    pub fn set_pointer(&mut self, kind: PointerKind, nx: f64, ny: f64, active: bool, now_sec: f64) {
        if kind == PointerKind::Touch || !active || !state_meta(self.cur_state).base_face {
            if self.pointer_active || self.follow_start.is_some() {
                self.pointer_active = false;
                self.follow_start = None;
                self.set_look_override(None, now_sec, TURN_TIME_SEC);
            }
            return;
        }
        let start = *self.follow_start.get_or_insert(now_sec);
        self.pointer_active = true;
        let tour = ease_out_quint(((now_sec - start) / TURN_TIME_SEC).clamp(0.0, 1.0));
        let nx_c = if nx.is_finite() {
            nx.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let ny_c = if ny.is_finite() {
            ny.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let target = LookOverride {
            yaw: -26.0 + nx_c * 16.0,
            pitch: 10.0 - ny_c * 13.0,
            mix: tour,
            spin: 360.0 * (1.0 - tour),
            wander: 0.0,
            blink: None,
        };
        self.set_look_override(Some(target), now_sec, LOOK_MORPH_SEC);
    }

    #[inline]
    pub const fn is_pointer_active(&self) -> bool {
        self.pointer_active
    }

    /// Applies an explicit `LookOverride` (`THINK_LOOK`/`ASLEEP_LOOK`/head-shake/tour), ignoring non-finite fields.
    pub fn set_look_override(&mut self, look: Option<LookOverride>, now_sec: f64, morph_sec: f64) {
        let current = self.look_at_time(now_sec);
        let raw = look.unwrap_or(LookOverride::REST);
        let sanitized = LookOverride {
            yaw: if raw.yaw.is_finite() {
                raw.yaw
            } else {
                current.yaw
            },
            pitch: if raw.pitch.is_finite() {
                raw.pitch
            } else {
                current.pitch
            },
            mix: if raw.mix.is_finite() {
                raw.mix.clamp(0.0, 1.0)
            } else {
                current.mix
            },
            spin: if raw.spin.is_finite() {
                raw.spin
            } else {
                current.spin
            },
            wander: if raw.wander.is_finite() {
                raw.wander.clamp(0.0, 1.0)
            } else {
                current.wander
            },
            blink: raw
                .blink
                .filter(|b| b.is_finite())
                .map(|b| b.clamp(0.0, 1.0)),
        };
        self.look_prev = Some(current);
        self.look_cur = sanitized;
        self.look_at = now_sec;
        self.look_morph = if morph_sec.is_finite() && morph_sec > 1e-6 {
            morph_sec
        } else {
            LOOK_MORPH_SEC
        };
    }

    /// Sets the active `LookOverride` immediately without introducing an extra morph layer.
    pub fn set_look_immediate(&mut self, look: LookOverride) {
        self.look_prev = None;
        self.look_cur = LookOverride {
            yaw: if look.yaw.is_finite() { look.yaw } else { 0.0 },
            pitch: if look.pitch.is_finite() {
                look.pitch
            } else {
                0.0
            },
            mix: if look.mix.is_finite() {
                look.mix.clamp(0.0, 1.0)
            } else {
                0.0
            },
            spin: if look.spin.is_finite() {
                look.spin
            } else {
                0.0
            },
            wander: if look.wander.is_finite() {
                look.wander.clamp(0.0, 1.0)
            } else {
                0.0
            },
            blink: look
                .blink
                .filter(|b| b.is_finite())
                .map(|b| b.clamp(0.0, 1.0)),
        };
        self.look_at = f64::NEG_INFINITY;
    }

    /// Samples the avatar frame at `now_sec` (or canonical frozen pose when `reduced_motion == true`).
    pub fn sample(&self, now_sec: f64, reduced_motion: bool) -> BloubFrameSample {
        if reduced_motion {
            let frozen_t = if self.cur_state == BloubParametricState::Idle {
                0.0
            } else {
                self.cur_state.canonical_pose_time()
            };
            return self.sample_frozen_at(frozen_t);
        }
        let effective_t = (if now_sec.is_finite() { now_sec } else { 0.0 }) + self.initial_phase;
        self.compose_frame_at(effective_t, false)
    }

    /// Samples a static frozen pose (`frozenAt`) with organic wander/float/blink disabled.
    pub fn sample_frozen_at(&self, frozen_sec: f64) -> BloubFrameSample {
        let t = if frozen_sec.is_finite() {
            frozen_sec.max(0.0)
        } else {
            0.0
        };
        self.compose_frame_at(t, true)
    }

    fn shape_radii_at(&self, t: f64) -> [f64; 64] {
        let target = engine_shape_radii(self.cur_shape);
        let Some(prev) = self.shape_prev_radii else {
            return target;
        };
        let r = (t - self.shape_at) / SHAPE_MORPH_SEC;
        if r >= 1.0 || !r.is_finite() {
            return target;
        }
        let u = ease_out_quint(r.clamp(0.0, 1.0));
        let mut out = [0.0; 64];
        for i in 0..64 {
            out[i] = prev[i] + (target[i] - prev[i]) * u;
        }
        out
    }

    fn expression_at(&self, t: f64) -> ExpressionDef {
        let Some(prev) = self.expr_prev else {
            return self.cur_expr;
        };
        let r = (t - self.expr_at) / SHAPE_MORPH_SEC;
        if r >= 1.0 || !r.is_finite() {
            return self.cur_expr;
        }
        blend_expression(&prev, &self.cur_expr, ease_out_quint(r.clamp(0.0, 1.0)))
    }

    fn eval_single_state(&self, state: BloubParametricState, elapsed: f64, t: f64) -> RawPose {
        let mut pose = eval_state_raw_pose(state, elapsed);
        let meta = state_meta(state);
        if meta.base_body {
            pose.sil.radii = self.shape_radii_at(t);
        }
        if meta.base_face {
            let face = self.expression_at(t);
            pose.gaze = face.gaze;
            pose.split = face.split;
            pose.eyes = face.eyes;
        }
        pose
    }

    fn pose_composee(&self, t: f64) -> RawPose {
        let cur_meta = state_meta(self.cur_state);
        let elapsed_cur = if self.t_cur.is_finite() {
            (t - self.t_cur).max(0.0) + self.pose_phase
        } else {
            t.max(0.0) + self.pose_phase
        };
        let b = self.eval_single_state(self.cur_state, elapsed_cur, t);
        let Some(prev_st) = self.prev_state else {
            return b;
        };
        let r = (t - self.t_cur) / cur_meta.morph;
        if r >= 1.0 || !r.is_finite() {
            return b;
        }
        let u = ease_out_quint(r.clamp(0.0, 1.0));
        let a = if let Some(ref frozen) = self.depart_fige {
            frozen.clone()
        } else {
            let elapsed_prev = if self.t_prev.is_finite() {
                (t - self.t_prev).max(0.0) + self.prev_pose_phase
            } else {
                t.max(0.0) + self.prev_pose_phase
            };
            self.eval_single_state(prev_st, elapsed_prev, t)
        };
        blend_raw_pose(&a, &b, u)
    }

    fn decalage_for_face_entry(
        shape: EngineShapeId,
        state: BloubParametricState,
        face: &ExpressionDef,
        custom: bool,
    ) -> DecalageOffset {
        if custom {
            decalage_for_custom_face(shape, state, face)
        } else {
            decalage_for(shape, state, Some(face.id))
        }
    }

    fn decalage_for_shape_and_state(
        &self,
        shape: EngineShapeId,
        state: BloubParametricState,
        t: f64,
    ) -> DecalageOffset {
        let meta = state_meta(state);
        if !meta.base_body {
            return DecalageOffset::default();
        }
        if !meta.base_face {
            return decalage_for(shape, state, None);
        }
        let target =
            Self::decalage_for_face_entry(shape, state, &self.cur_expr, self.cur_expr_custom);
        if self.expr_prev.is_none() || self.expr_depart.is_empty() {
            return target;
        }
        let r = (t - self.expr_at) / SHAPE_MORPH_SEC;
        if r >= 1.0 || !r.is_finite() {
            return target;
        }
        let e = ease_out_quint(r.clamp(0.0, 1.0));
        let mut sx = target.x * e;
        let mut sy = target.y * e;
        for w in &self.expr_depart {
            let d = Self::decalage_for_face_entry(shape, state, &w.face, w.custom);
            let weight = w.poids * (1.0 - e);
            sx += d.x * weight;
            sy += d.y * weight;
        }
        DecalageOffset { x: sx, y: sy }
    }

    fn decalage_for_single_state(&self, state: BloubParametricState, t: f64) -> DecalageOffset {
        let target = self.decalage_for_shape_and_state(self.cur_shape, state, t);
        if self.shape_prev_radii.is_none() || self.shape_depart.is_empty() {
            return target;
        }
        let r = (t - self.shape_at) / SHAPE_MORPH_SEC;
        if r >= 1.0 || !r.is_finite() {
            return target;
        }
        let e = ease_out_quint(r.clamp(0.0, 1.0));
        let mut sx = target.x * e;
        let mut sy = target.y * e;
        for w in &self.shape_depart {
            let d = self.decalage_for_shape_and_state(w.shape, state, t);
            let weight = w.poids * (1.0 - e);
            sx += d.x * weight;
            sy += d.y * weight;
        }
        DecalageOffset { x: sx, y: sy }
    }

    fn decalage_compose(&self, t: f64) -> DecalageOffset {
        let db = self.decalage_for_single_state(self.cur_state, t);
        let Some(prev_st) = self.prev_state else {
            return db;
        };
        let cur_meta = state_meta(self.cur_state);
        let r = (t - self.t_cur) / cur_meta.morph;
        if r >= 1.0 || !r.is_finite() {
            return db;
        }
        let u = ease_out_quint(r.clamp(0.0, 1.0));
        let da = self
            .decalage_fige
            .unwrap_or_else(|| self.decalage_for_single_state(prev_st, t));
        DecalageOffset {
            x: da.x + (db.x - da.x) * u,
            y: da.y + (db.y - da.y) * u,
        }
    }

    fn look_at_time(&self, t: f64) -> LookOverride {
        let Some(prev) = self.look_prev else {
            return self.look_cur;
        };
        let r = (t - self.look_at) / self.look_morph.max(1e-6);
        if r >= 1.0 || !r.is_finite() {
            return self.look_cur;
        }
        let u = ease_out_quint(r.clamp(0.0, 1.0));
        let lerp = |a: f64, b: f64| a + (b - a) * u;
        let blink = if prev.blink.is_some() || self.look_cur.blink.is_some() {
            Some(lerp(
                prev.blink.unwrap_or(1.0),
                self.look_cur.blink.unwrap_or(1.0),
            ))
        } else {
            None
        };
        LookOverride {
            yaw: lerp(prev.yaw, self.look_cur.yaw),
            pitch: lerp(prev.pitch, self.look_cur.pitch),
            mix: lerp(prev.mix, self.look_cur.mix),
            spin: lerp(prev.spin, self.look_cur.spin),
            wander: lerp(prev.wander, self.look_cur.wander),
            blink,
        }
    }

    fn compose_frame_at(&self, t: f64, frozen: bool) -> BloubFrameSample {
        let mut pose = if frozen {
            let mut p = eval_state_raw_pose(self.cur_state, t);
            let meta = state_meta(self.cur_state);
            if meta.base_body {
                p.sil.radii = engine_shape_radii(self.cur_shape);
            }
            if meta.base_face {
                p.gaze = self.cur_expr.gaze;
                p.split = self.cur_expr.split;
                p.eyes = self.cur_expr.eyes;
            }
            p
        } else {
            self.pose_composee(t)
        };

        let decalage = if self.decalage_disabled {
            DecalageOffset::default()
        } else if frozen {
            Self::decalage_for_face_entry(
                self.cur_shape,
                self.cur_state,
                &self.cur_expr,
                self.cur_expr_custom,
            )
        } else {
            self.decalage_compose(t)
        };
        let decalage = if self.decalage_disabled {
            DecalageOffset::default()
        } else if state_meta(self.cur_state).base_body || !frozen {
            if frozen && !state_meta(self.cur_state).base_face {
                decalage_for(self.cur_shape, self.cur_state, None)
            } else {
                decalage
            }
        } else {
            DecalageOffset::default()
        };

        let look = if frozen {
            self.look_cur
        } else {
            self.look_at_time(t)
        };
        let eyes_visible = pose.eye_alpha > 0.01;
        let eff_wander = if !frozen && eyes_visible {
            look.wander
        } else {
            0.0
        };
        let life = liveliness_at(t, eff_wander, !frozen && eyes_visible, !frozen);

        let effective_lid = if frozen {
            1.0
        } else {
            let p = ((t - self.blink_at) / BLINK_IN_DURATION_SEC).clamp(0.0, 1.0);
            let m = if self.blink_at.is_finite() && p < 1.0 {
                (2.0 * p - 1.0).abs()
            } else {
                1.0
            };
            let h = life.lid.min(m);
            match look.blink {
                None => h,
                Some(b) if (b - 1.0).abs() < 1e-12 => h,
                Some(b) => 1.0 - (1.0 - h) * b.clamp(0.0, 1.0),
            }
        };

        pose.sil.sy *= life.breath_sy;
        let gaze = GazeAngles {
            yaw: pose.gaze.yaw + (look.yaw - pose.gaze.yaw) * look.mix + life.d_yaw - look.spin,
            pitch: pose.gaze.pitch + (look.pitch - pose.gaze.pitch) * look.mix + life.d_pitch,
            roll: pose.gaze.roll + life.d_roll,
        };
        let mut eyes = compose_eye_transforms(
            &pose.sil,
            gaze,
            pose.split,
            &pose.eyes,
            pose.eye_alpha,
            effective_lid,
            pose.off_x + life.drift_x,
            pose.off_y + life.drift_y,
            decalage,
            RAYON,
            self.eye_scale,
        );
        let zero_clipping = if !self.decalage_disabled && state_meta(self.cur_state).base_body {
            fit_eyes_zero_clipping(&pose.sil, &mut eyes)
        } else {
            verify_eyes_zero_clipping(&pose.sil, &eyes)
        };
        let body_path = silhouette_svg_path(&pose.sil, RAYON);

        let dots = pose
            .dots
            .into_iter()
            .map(|d| DotSample {
                x: d.x * RAYON,
                y: d.y * RAYON,
                r: d.r * RAYON,
                ..d
            })
            .collect();
        let arcs = pose
            .arcs
            .into_iter()
            .map(|a| sample_orbital_arc(&a.seed, a.t, RAYON, a.id, a.opacity))
            .collect();
        let notif = pose.notif.map(|n| NotifSample {
            x: n.x * RAYON,
            y: n.y * RAYON,
            r: n.r * RAYON,
            notch: n.notch * RAYON,
        });

        BloubFrameSample {
            shape: self.cur_shape,
            state: self.cur_state,
            expression: self.cur_expr.id,
            time_sec: t,
            silhouette: pose.sil,
            body_path,
            breath_sy: life.breath_sy,
            wander_active: !frozen && eyes_visible && eff_wander > 1e-6,
            gaze,
            split: pose.split,
            eyes,
            zero_clipping,
            body_alpha: pose.body_alpha,
            eye_alpha: pose.eye_alpha,
            dots,
            arcs,
            notif,
            dots_behind: pose.dots_behind,
        }
    }
}
