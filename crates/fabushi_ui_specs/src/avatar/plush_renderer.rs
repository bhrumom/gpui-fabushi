//! Pure-Rust `PlushFeltRenderer` frame sampler (zero asset disk I/O, zero GPUI dependency).

use std::f64::consts::PI;

use crate::contracts::avatar::{
    AgentStepActivity, AvatarHue, AvatarMood, BloubExpression, BloubShape, EngineShapeId,
    PlushState, PlushTransition, activity_mood_presentation, bloub_avatar_profile,
    plush_mood_presentation,
};

use super::bot_engine::BloubBotEngine;
use super::bot_engine_pose::{BloubFrameSample, LookOverride, SHAPE_MORPH_SEC};
use super::eyefit_data::{ExpressionDef, expression_def};
use super::plush_motion::*;
use super::plush_tint::*;
use super::silhouettes::RAYON;

pub struct PlushFeltRenderer {
    character: Option<PlushCharacterId>,
    shape: EngineShapeId,
    ink_hex: String,
    expression: BloubExpression,
    expression_override: Option<BloubExpression>,
    state: PlushState,
    transition: PlushTransition,
    eye_scale: f64,
    pointer_gaze: Option<(f64, f64)>,
    avant: BodyTarget,
    apres: BodyTarget,
    queued_target: Option<BodyTarget>,
    transition_start_sec: f64,
    in_transition: bool,
    state_change_sec: f64,
    look_origin: PlushLook,
    last_look: PlushLook,
    dots_track: DecorTrack,
    zs_track: DecorTrack,
    pad_fade: PadFadeState,
    engine: BloubBotEngine,
    last_clock_sec: f64,
}

pub const fn bloub_shape_to_engine(shape: BloubShape) -> EngineShapeId {
    match shape {
        BloubShape::Cercle => EngineShapeId::Cercle,
        BloubShape::Galet => EngineShapeId::Galet,
        BloubShape::Squircle => EngineShapeId::Squircle,
        BloubShape::Capsule => EngineShapeId::Capsule,
        BloubShape::Triangle => EngineShapeId::Triangle,
        BloubShape::Hexagone => EngineShapeId::Hexagone,
        BloubShape::Nuage => EngineShapeId::Nuage,
        BloubShape::Carre => EngineShapeId::Carre,
        BloubShape::Losange => EngineShapeId::Losange,
        BloubShape::Pentagone => EngineShapeId::Pentagone,
        BloubShape::Fantome => EngineShapeId::Fantome,
        BloubShape::Meduse => EngineShapeId::Meduse,
        BloubShape::Poulpe => EngineShapeId::Poulpe,
    }
}

impl PlushFeltRenderer {
    pub fn new(
        shape: EngineShapeId,
        color_hex: &str,
        expression: BloubExpression,
        state: PlushState,
    ) -> Self {
        let target = BodyTarget::from_config(None, shape, color_hex);
        let initial_look = look_of(state);
        let dots_track = if state == PlushState::Thinking {
            DecorTrack::SHOWN
        } else {
            DecorTrack::OFF
        };
        let zs_track = if state == PlushState::Asleep {
            DecorTrack::SHOWN
        } else {
            DecorTrack::OFF
        };
        let mut engine = BloubBotEngine::new(shape, expression, engine_state_of(state));
        engine.set_decalage_disabled(false);
        let mut renderer = Self {
            character: None,
            shape,
            ink_hex: target.ink_hex.clone(),
            expression,
            expression_override: None,
            state,
            transition: PlushTransition::Flip,
            eye_scale: 1.0,
            pointer_gaze: None,
            avant: target.clone(),
            apres: target,
            queued_target: None,
            transition_start_sec: f64::NEG_INFINITY,
            in_transition: false,
            state_change_sec: f64::NEG_INFINITY,
            look_origin: initial_look,
            last_look: initial_look,
            dots_track,
            zs_track,
            pad_fade: PadFadeState::NONE,
            engine,
            last_clock_sec: 0.0,
        };
        renderer.sync_engine_face(None);
        renderer
    }

    pub fn for_character(character: PlushCharacterId, state: PlushState) -> Self {
        let spec = character.spec();
        let mut renderer = Self::new(spec.engine_shape, spec.ink, BloubExpression::Neutre, state);
        renderer.character = Some(character);
        let target = BodyTarget::from_config(Some(character), spec.engine_shape, spec.ink);
        renderer.ink_hex = target.ink_hex.clone();
        renderer.avant = target.clone();
        renderer.apres = target;
        renderer.engine.set_decalage_disabled(true);
        renderer.sync_engine_face(None);
        renderer
    }

    pub fn for_seed(
        seed: &str,
        hue: Option<AvatarHue>,
        color: Option<&str>,
        mood: AvatarMood,
    ) -> Self {
        Self::for_seed_with_activity(seed, None, hue, color, mood, None)
    }

    /// Resolves a deterministic 3D `PlushFeltRenderer` from `seed` with optional explicit
    /// `shape_override`, `hue`/`color`, `mood`, and tool `activity` (`activity_mood_presentation`).
    pub fn for_seed_with_activity(
        seed: &str,
        shape_override: Option<BloubShape>,
        hue: Option<AvatarHue>,
        color: Option<&str>,
        mood: AvatarMood,
        activity: Option<AgentStepActivity>,
    ) -> Self {
        let profile = bloub_avatar_profile(seed, hue, color);
        let resolved_shape = shape_override.unwrap_or(profile.shape);
        let mood_pres = match activity {
            Some(act) => activity_mood_presentation(act),
            None => plush_mood_presentation(mood),
        };
        let expr = mood_pres.expression.unwrap_or(profile.expression);
        let mut renderer = Self::new(
            bloub_shape_to_engine(resolved_shape),
            &profile.color,
            expr,
            mood_pres.state,
        );
        renderer.transition = PlushTransition::Pop;
        renderer
    }

    fn desired_engine_face(&self, target: &BodyTarget) -> (ExpressionDef, bool) {
        let resting = self.resting_face_for(target);
        match self.state {
            PlushState::Asleep => (asleep_face(), true),
            PlushState::Failed => (failed_face(&resting), true),
            _ => {
                let is_custom = target.character.is_some() && self.expression_override.is_none();
                (resting, is_custom)
            }
        }
    }

    fn sync_engine_face(&mut self, morph_at_sec: Option<f64>) {
        let (face, is_custom) = self.desired_engine_face(&self.apres);
        match morph_at_sec.filter(|t| t.is_finite()) {
            Some(now_sec) => {
                if is_custom {
                    self.engine.set_expression_def(face, now_sec);
                } else {
                    self.engine.set_expression(face.id, now_sec);
                }
            }
            None => {
                if is_custom {
                    self.engine.set_expression_def_immediate(face);
                } else {
                    self.engine.set_expression(face.id, f64::NEG_INFINITY);
                }
            }
        }
    }

    fn push_body_target(&mut self, next: BodyTarget, now_sec: f64) {
        if self.apres.key == next.key {
            self.queued_target = None;
            if self.avant.key == next.key {
                self.avant = next.clone();
            }
            self.apres = next;
            return;
        }
        if self.in_transition && self.transition != PlushTransition::Cut {
            self.queued_target = Some(next);
            return;
        }
        self.queued_target = None;
        if self.transition == PlushTransition::Cut || !now_sec.is_finite() {
            self.avant = next.clone();
            self.apres = next;
            self.transition_start_sec = f64::NEG_INFINITY;
            self.in_transition = false;
            return;
        }
        self.in_transition = true;
        self.avant = self.apres.clone();
        self.apres = next;
        self.transition_start_sec = now_sec;
    }

    pub fn set_character(&mut self, character: Option<PlushCharacterId>, now_sec: f64) {
        if self.character == character {
            return;
        }
        self.character = character;
        if let Some(ch) = character {
            let spec = ch.spec();
            self.shape = spec.engine_shape;
            self.ink_hex = spec.ink.to_owned();
        }
        let next = BodyTarget::from_config(self.character, self.shape, &self.ink_hex);
        self.engine.set_decalage_disabled(self.character.is_some());
        self.engine.set_shape(next.shape, now_sec);
        self.push_body_target(next, now_sec);
        self.sync_engine_face(Some(now_sec));
    }

    pub fn set_shape(&mut self, shape: EngineShapeId, now_sec: f64) {
        if self.character.is_none() && self.shape == shape {
            return;
        }
        self.character = None;
        self.shape = shape;
        let next = BodyTarget::from_config(None, self.shape, &self.ink_hex);
        self.engine.set_decalage_disabled(false);
        self.engine.set_shape(self.shape, now_sec);
        self.push_body_target(next, now_sec);
        self.sync_engine_face(Some(now_sec));
    }

    pub fn set_color(&mut self, color_hex: &str, now_sec: f64) {
        if self.character.is_some() {
            return;
        }
        let resolved = resolve_ink_hex(color_hex);
        if self.ink_hex == resolved {
            return;
        }
        self.ink_hex = resolved;
        let next = BodyTarget::from_config(None, self.shape, &self.ink_hex);
        self.push_body_target(next, now_sec);
    }

    /// Sets the expression immediately (used for setup / deterministic snapshot rendering).
    pub fn set_expression(&mut self, expression: BloubExpression) {
        self.expression = expression;
        self.expression_override = Some(expression);
        self.sync_engine_face(None);
    }

    /// Smoothly morphs the avatar's expression at `now_sec` (`0.45s` `easeOutQuint`).
    pub fn set_expression_at(&mut self, expression: BloubExpression, now_sec: f64) {
        if self.expression == expression && self.expression_override == Some(expression) {
            return;
        }
        self.expression = expression;
        self.expression_override = Some(expression);
        self.sync_engine_face(Some(now_sec));
    }

    pub fn clear_expression_override(&mut self) {
        self.expression_override = None;
        self.sync_engine_face(None);
    }

    /// Clears the expression override and smoothly morphs back to the resting face at `now_sec`.
    pub fn clear_expression_override_at(&mut self, now_sec: f64) {
        if self.expression_override.is_none() {
            return;
        }
        self.expression_override = None;
        self.sync_engine_face(Some(now_sec));
    }

    pub fn set_transition(&mut self, transition: PlushTransition) {
        self.transition = transition;
    }

    pub fn set_eye_scale(&mut self, eye_scale: f64) {
        self.eye_scale = if eye_scale.is_finite() && eye_scale > 0.0 {
            eye_scale
        } else {
            1.0
        };
    }

    pub fn set_pointer_gaze(&mut self, normalized_xy: Option<(f64, f64)>) {
        self.pointer_gaze = normalized_xy.map(|(x, y)| (x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0)));
    }

    pub const fn character(&self) -> Option<PlushCharacterId> {
        self.character
    }

    pub const fn shape(&self) -> EngineShapeId {
        self.shape
    }

    pub fn ink_hex(&self) -> &str {
        &self.ink_hex
    }

    pub const fn state(&self) -> PlushState {
        self.state
    }

    pub const fn expression(&self) -> BloubExpression {
        self.expression
    }

    pub const fn transition(&self) -> PlushTransition {
        self.transition
    }

    pub const fn eye_scale(&self) -> f64 {
        self.eye_scale
    }

    pub const fn last_clock_sec(&self) -> f64 {
        self.last_clock_sec
    }

    pub fn is_in_transition(&self) -> bool {
        self.in_transition
    }

    fn current_pads(&self, state: PlushState) -> [PlushPadSpec; 2] {
        let resting = self.resting_face_for(&self.apres);
        if state == PlushState::Failed {
            failed_symmetric_pads(self.apres.pads, &resting)
        } else {
            self.apres.pads
        }
    }

    fn resting_face_for(&self, target: &BodyTarget) -> ExpressionDef {
        if let Some(ch) = target.character {
            if self.expression_override.is_none() {
                let spec = ch.spec();
                return ExpressionDef {
                    id: self.expression,
                    gaze: spec.gaze,
                    split: spec.split,
                    eyes: spec.eyes,
                };
            }
        }
        expression_def(self.expression)
    }

    pub fn set_state(&mut self, next_state: PlushState, now_sec: f64) {
        if next_state == self.state {
            return;
        }
        let prev_state = self.state;
        if (next_state == PlushState::Failed) != (prev_state == PlushState::Failed)
            && now_sec.is_finite()
        {
            let prev_pads = self.current_pads(prev_state);
            let cur_progress = self.pad_fade.progress(now_sec);
            self.pad_fade = PadFadeState {
                from_pads: Some(prev_pads),
                at: now_sec,
                start: 1.0 - cur_progress,
            };
        }
        self.look_origin = self.last_look;
        self.state = next_state;
        self.state_change_sec = now_sec;
        self.dots_track = toggle_decor(
            self.dots_track,
            next_state == PlushState::Thinking,
            now_sec,
            next_state,
        );
        self.zs_track = toggle_decor(
            self.zs_track,
            next_state == PlushState::Asleep,
            now_sec,
            next_state,
        );
        self.engine
            .set_state(engine_state_of(self.state), now_sec, 0.0);
        self.sync_engine_face(Some(now_sec));
    }

    pub fn sample_plush_frame(&mut self, now_sec: f64, reduced_motion: bool) -> PlushFrameSample {
        let sample_t = if reduced_motion {
            self.state.frozen_pose_time()
        } else if now_sec.is_finite() {
            now_sec.max(0.0)
        } else {
            0.0
        };
        self.last_clock_sec = sample_t;

        let mut trans_elapsed = if reduced_motion || !self.in_transition {
            transition_duration(self.transition)
        } else {
            (sample_t - self.transition_start_sec).max(0.0)
        };
        let mut trans_sample = if reduced_motion || !self.in_transition {
            PlushTransitionSample {
                corps: TransitionBodyStage::Apres,
                melange: 1.0,
                sx: 1.0,
                sy: 1.0,
                bascule: true,
                fini: true,
            }
        } else {
            sample_transition(self.transition, trans_elapsed)
        };
        if self.in_transition && trans_sample.fini {
            self.in_transition = false;
            self.avant = self.apres.clone();
            if let Some(queued) = self.queued_target.take() {
                self.push_body_target(queued, sample_t);
                trans_elapsed = 0.0;
                trans_sample = sample_transition(self.transition, 0.0);
            }
        }

        let shown = if trans_sample.bascule {
            self.apres.clone()
        } else {
            self.avant.clone()
        };
        let state_elapsed = if !reduced_motion && self.state_change_sec.is_finite() {
            (sample_t - self.state_change_sec).max(0.0)
        } else {
            10.0
        };
        let look = if reduced_motion {
            PlushLook {
                wander: 0.0,
                spin: 0.0,
                ..look_of(self.state)
            }
        } else if self.state_change_sec.is_finite() {
            enter_look(self.look_origin, self.state, state_elapsed)
        } else {
            look_of(self.state)
        };
        self.last_look = look;
        let shake_deg = if !reduced_motion && self.state == PlushState::Failed {
            shake_deg_at(state_elapsed)
        } else {
            0.0
        };

        let mut engine_look = LookOverride {
            yaw: look.yaw,
            pitch: look.pitch,
            mix: look.mix,
            spin: look.spin,
            wander: look.wander,
            blink: look.blink,
        };
        if !reduced_motion
            && matches!(
                self.state,
                PlushState::Idle | PlushState::Wink | PlushState::Wide | PlushState::Notify
            )
        {
            if let Some((nx, ny)) = self.pointer_gaze {
                engine_look.yaw = -26.0 + nx * 16.0;
                engine_look.pitch = 10.0 - ny * 13.0;
                engine_look.mix = 1.0;
                engine_look.wander = 0.0;
            }
        }
        self.engine.set_look_immediate(engine_look);
        let engine_sample = self.engine.sample(sample_t, reduced_motion);

        let resting_face = self.resting_face_for(&shown);
        let active_pads = if self.state == PlushState::Failed {
            failed_symmetric_pads(shown.pads, &resting_face)
        } else {
            shown.pads
        };

        self.build_frame_sample(
            sample_t,
            reduced_motion,
            state_elapsed,
            &shown,
            active_pads,
            shake_deg,
            &engine_sample,
            trans_elapsed,
            trans_sample,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_frame_sample(
        &self,
        sample_t: f64,
        reduced_motion: bool,
        state_elapsed: f64,
        shown: &BodyTarget,
        active_pads: [PlushPadSpec; 2],
        shake_deg: f64,
        engine_sample: &BloubFrameSample,
        trans_elapsed: f64,
        trans_sample: PlushTransitionSample,
    ) -> PlushFrameSample {
        let raw_eyes = engine_sample.eyes;
        let sil = engine_sample.silhouette.clone();
        let gaze = engine_sample.gaze;
        let breath_sy = engine_sample.breath_sy;
        let zero_clipping = engine_sample.zero_clipping;

        let scale_inputs: [([f64; 6], f64, f64); 2] = std::array::from_fn(|idx| {
            let mut m = raw_eyes[idx].matrix;
            m[4] += active_pads[idx].dx * RAYON;
            m[5] += active_pads[idx].dy * RAYON;
            (m, raw_eyes[idx].w, raw_eyes[idx].h)
        });
        let rim_offsets = eye_scale_offsets(&scale_inputs, self.eye_scale);

        let z_level = if reduced_motion {
            if self.state == PlushState::Asleep {
                1.0
            } else {
                0.0
            }
        } else {
            decor_level(self.zs_track, sample_t)
        };
        let pad_fade = if reduced_motion {
            1.0
        } else {
            self.pad_fade.progress(sample_t)
        };

        let eyes: [PlushEyeLayer; 2] = std::array::from_fn(|idx| {
            let tr = raw_eyes[idx];
            let pad = active_pads[idx];
            let (cap_w, cap_h) = rest_capsule(&tr.matrix, tr.open_squash, tr.rest_open, tr.w, tr.h);
            let pieces = pad_pieces(&pad, cap_w, cap_h);
            let (fade_from_pad, fade_from_pieces) = match self.pad_fade.from_pads {
                Some(prev) if pad_fade < 1.0 && prev[idx].file_x != pad.file_x => {
                    (Some(prev[idx]), pad_pieces(&prev[idx], cap_w, cap_h))
                }
                _ => (None, Vec::new()),
            };
            let inner_unsquash = unsquash_matrix(&tr.matrix, tr.open_squash);
            let lid = if z_level < 1.0 {
                lid_mask(
                    &tr.matrix,
                    tr.open_squash,
                    tr.rest_open,
                    (cap_w * 0.5, cap_h * 0.5),
                    pad_extent(&pieces),
                )
            } else {
                None
            };
            let closed_arc = if z_level > 0.0 {
                Some(PlushClosedArc {
                    w: tr.w,
                    stroke_width: tr.w * CLOSED_EYE_STROKE,
                    bend_y: tr.w * CLOSED_EYE_BEND,
                    opacity: z_level,
                    color: CLOSED_EYE_COLOR,
                })
            } else {
                None
            };
            PlushEyeLayer {
                transform: tr,
                pad,
                fade_from_pad,
                fade_from_pieces,
                pad_fade,
                inner_unsquash,
                pieces,
                pad_opacity: (1.0 - z_level).clamp(0.0, 1.0),
                translate_x: pad.dx * RAYON + rim_offsets[idx].0,
                translate_y: pad.dy * RAYON + rim_offsets[idx].1,
                lid,
                closed_arc,
            }
        });

        let busy_dots = if reduced_motion {
            if self.state == PlushState::Thinking {
                thinking_dots(DecorTrack::SHOWN, sample_t)
            } else {
                Vec::new()
            }
        } else {
            thinking_dots(self.dots_track, sample_t)
        };
        let sleep_zs_out = if reduced_motion {
            if self.state == PlushState::Asleep {
                sleep_zs(DecorTrack::SHOWN, 1.2)
            } else {
                Vec::new()
            }
        } else {
            sleep_zs(self.zs_track, sample_t)
        };
        let notif_ball = if self.state == PlushState::Notify || engine_sample.notif.is_some() {
            let t = clamp01(state_elapsed / SHAPE_MORPH_SEC);
            let over = if t < 1.0 {
                1.0 + 0.14 * (t * PI).sin() * (1.0 - 0.35 * t)
            } else {
                1.0
            };
            let r = 0.15 * over;
            let ang = (-42.0_f64).to_radians();
            Some(ball_box(
                ang.cos() * 1.003,
                ang.sin() * 1.003,
                r,
                1.0,
                RAYON,
            ))
        } else {
            None
        };
        let body_path = engine_sample.body_path.clone();

        PlushFrameSample {
            character: shown.character,
            shape: shown.shape,
            state: self.state,
            expression: self.expression,
            ink_hex: shown.ink_hex.clone(),
            time_sec: sample_t,
            body_alpha: engine_sample.body_alpha,
            breath_sy,
            body_path,
            silhouette: sil,
            gaze,
            split: engine_sample.split,
            zero_clipping,
            eye_scale: self.eye_scale,
            pad_blend: PAD_BLEND_MODE,
            eyes,
            busy_dots,
            notify_color: notif_ball.map(|_| NOTIFY_COLOR),
            notif_ball,
            sleep_zs: sleep_zs_out,
            shake_deg,
            transition: self.transition,
            transition_elapsed_sec: trans_elapsed,
            transition_sample: trans_sample,
            avant_body_asset: self.avant.body_asset.clone(),
            avant_ink_hex: self.avant.tint_hex.clone(),
            avant_radii: self.avant.radii,
            apres_body_asset: self.apres.body_asset.clone(),
            apres_ink_hex: self.apres.tint_hex.clone(),
            apres_radii: self.apres.radii,
        }
    }
}
