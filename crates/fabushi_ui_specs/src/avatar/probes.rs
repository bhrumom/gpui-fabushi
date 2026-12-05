//! Pure-Rust M2 avatar physics, horizon cull, and mid-morph probes (zero GPUI dependency).

use crate::contracts::avatar::{BloubExpression, BloubParametricState, EngineShapeId};
use serde::{Deserialize, Serialize};

use super::bot_engine::BloubBotEngine;
use super::clusters::{AgentAvatarController, AgentAvatarProps};
use super::crew_pile::CrewPile;
use super::crew_pile_physics::{
    BREATHE_PERIOD, CHARACTERS, CrewPilePhase, CrewRoom, DEFAULT_ROOM, ITERATIONS, STEP,
};
use super::eyefit_data::{
    DecalageOffset, GazeAngles, compose_eye_transforms, expression_def, project_eyes_3d,
};
use super::silhouettes::{RAYON, Silhouette, engine_shape_radii};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrewPilePhysicsProbeReport {
    pub step_hz: u32,
    pub solver_iterations: usize,
    pub body_count: usize,
    pub characters: Vec<String>,
    pub breathe_period_sec: f64,
    pub phase: CrewPilePhase,
    pub settled: bool,
}

pub fn probe_crew_pile_physics(
    room: Option<CrewRoom>,
    seed: Option<u32>,
) -> CrewPilePhysicsProbeReport {
    let mut pile = CrewPile::new(
        seed.unwrap_or(0xC0FF_EE42),
        false,
        room.unwrap_or(DEFAULT_ROOM),
    );
    pile.step(0.6);
    let mut seen_chars: Vec<String> = CHARACTERS.iter().map(|c| c.slug.to_string()).collect();
    for member in &pile.crew {
        let s = member.slug.to_string();
        if !seen_chars.contains(&s) {
            seen_chars.push(s);
        }
    }
    CrewPilePhysicsProbeReport {
        step_hz: (1.0 / STEP).round() as u32,
        solver_iterations: ITERATIONS,
        body_count: pile.bodies.len(),
        characters: seen_chars,
        breathe_period_sec: BREATHE_PERIOD,
        phase: pile.phase(),
        settled: pile.settled(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrewPileReducedMotionProbeReport {
    pub max_squash: f64,
    pub max_tilt: f64,
    pub all_faces_idle: bool,
    pub failed_url_fallback: bool,
    pub body_count: usize,
}

pub fn probe_crew_pile_reduced_motion_and_broken_url(
    room: Option<CrewRoom>,
    seed: Option<u32>,
) -> CrewPileReducedMotionProbeReport {
    let pile = CrewPile::new(
        seed.unwrap_or(0xC0FF_EE42),
        true,
        room.unwrap_or(DEFAULT_ROOM),
    );
    let summary = pile.reduced_motion_summary();

    let broken_url = "file:///nonexistent/openbot_corrupt_avatar.webp";
    let mut props = AgentAvatarProps::new("agent-1");
    props.avatar_url = Some(broken_url.to_string());
    props.reduced_motion = true;
    let mut controller = AgentAvatarController::new("agent-1");
    controller.sync_url(props.avatar_url.as_deref());
    controller.mark_image_failed(broken_url);
    let resolved = controller.resolve(&props);

    CrewPileReducedMotionProbeReport {
        max_squash: summary.max_squash,
        max_tilt: summary.max_tilt,
        all_faces_idle: summary.all_faces_idle,
        failed_url_fallback: !resolved.uses_custom_image,
        body_count: pile.bodies.len(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarHorizonCullProbeReport {
    pub culled_at_0_02: bool,
    pub alpha_at_0_02: f64,
    pub culled_at_0_06: bool,
    pub alpha_at_0_06: f64,
}

pub fn probe_avatar_horizon_cull() -> AvatarHorizonCullProbeReport {
    let split = 16.0;
    let find_yaw_for_depth = |target_depth: f64| -> f64 {
        let mut lo = 0.0_f64;
        let mut hi = 110.0_f64;
        for _ in 0..48 {
            let mid = (lo + hi) * 0.5;
            let basis = project_eyes_3d(
                GazeAngles {
                    yaw: mid,
                    pitch: 0.0,
                    roll: 0.0,
                },
                RAYON,
                split,
            );
            let min_d = basis[0].depth.min(basis[1].depth);
            if min_d > target_depth {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo + hi) * 0.5
    };

    let sil = Silhouette {
        radii: engine_shape_radii(EngineShapeId::Cercle),
        rot: 0.0,
        cx: 0.0,
        cy: 0.0,
        sx: 1.0,
        sy: 1.0,
    };
    let face = expression_def(BloubExpression::Neutre);
    let yaw_002 = find_yaw_for_depth(0.019_999);
    let eyes_002 = compose_eye_transforms(
        &sil,
        GazeAngles {
            yaw: yaw_002,
            pitch: 0.0,
            roll: 0.0,
        },
        split,
        &face.eyes,
        1.0,
        1.0,
        0.0,
        0.0,
        DecalageOffset::default(),
        RAYON,
        1.0,
    );
    let far_002 = if eyes_002[0].depth <= eyes_002[1].depth {
        eyes_002[0]
    } else {
        eyes_002[1]
    };

    let yaw_006 = find_yaw_for_depth(0.06);
    let eyes_006 = compose_eye_transforms(
        &sil,
        GazeAngles {
            yaw: yaw_006,
            pitch: 0.0,
            roll: 0.0,
        },
        split,
        &face.eyes,
        1.0,
        1.0,
        0.0,
        0.0,
        DecalageOffset::default(),
        RAYON,
        1.0,
    );
    let far_006 = if eyes_006[0].depth <= eyes_006[1].depth {
        eyes_006[0]
    } else {
        eyes_006[1]
    };

    AvatarHorizonCullProbeReport {
        culled_at_0_02: far_002.culled,
        alpha_at_0_02: far_002.alpha,
        culled_at_0_06: far_006.culled,
        alpha_at_0_06: far_006.alpha,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarMidMorphProbeReport {
    pub snapped_to_rest: bool,
    pub max_pose_jump: f64,
    pub switch_at_sec: f64,
}

pub fn probe_avatar_mid_morph() -> AvatarMidMorphProbeReport {
    let switch_t = 0.15;
    let rest_engine = BloubBotEngine::new(
        EngineShapeId::Pentagone,
        BloubExpression::Neutre,
        BloubParametricState::Idle,
    );
    let rest_sample = rest_engine.sample(switch_t, false);

    let mut engine = BloubBotEngine::new(
        EngineShapeId::Pentagone,
        BloubExpression::Neutre,
        BloubParametricState::Idle,
    );
    engine.set_state(BloubParametricState::Wide, 0.0, 0.0);
    let before_switch = engine.sample(switch_t, false);

    engine.set_state(BloubParametricState::Wink, switch_t, 0.0);
    let at_switch = engine.sample(switch_t, false);
    let shortly_after = engine.sample(switch_t + 0.004, false);

    let mut max_jump = 0.0_f64;
    for idx in 0..64 {
        let r_diff_0 =
            (at_switch.silhouette.radii[idx] - before_switch.silhouette.radii[idx]).abs();
        let r_diff_1 =
            (shortly_after.silhouette.radii[idx] - at_switch.silhouette.radii[idx]).abs();
        max_jump = max_jump.max(r_diff_0).max(r_diff_1);
    }
    for side in 0..2 {
        let ew_jump = ((shortly_after.eyes[side].w - before_switch.eyes[side].w) / RAYON).abs();
        let eh_jump = ((shortly_after.eyes[side].h - before_switch.eyes[side].h) / RAYON).abs();
        max_jump = max_jump.max(ew_jump).max(eh_jump);
    }

    let dist_from_rest = ((at_switch.eyes[0].h - rest_sample.eyes[0].h) / RAYON).abs()
        + ((at_switch.eyes[1].h - rest_sample.eyes[1].h) / RAYON).abs();
    let snapped_to_rest = dist_from_rest < 0.02;

    AvatarMidMorphProbeReport {
        snapped_to_rest,
        max_pose_jump: max_jump,
        switch_at_sec: switch_t,
    }
}
