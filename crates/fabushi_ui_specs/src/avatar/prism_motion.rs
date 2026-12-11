//! Deterministic living motion kinematics, eye expression state machine, and poke impulses
//! for Fabushi Prism 3D-SDF Rainbow & Jewel Laser Avatars (zero GPUI dependency).

use crate::contracts::avatar::{AgentStepActivity, AvatarMood};
use serde::{Deserialize, Serialize};

use super::prism_catalog::{PrismColorId, PrismFinish, PrismShapeId};

pub const PRISM_POWER_DURATION_SEC: f64 = 1.65;
pub const PRISM_LOOP_SEC: f64 = 7.2;
pub const PRISM_BLINK_DURATION_SEC: f64 = 0.16;

/// 14 SDF-lidded cutout eye profiles (matching `fabushi_prism_avatar_studio.html` `FACES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrismEyeFace {
    Neutral,
    Wide,
    Surprised,
    Focus,
    Think,
    Curious,
    Content,
    Sleepy,
    Worried,
    Determined,
    Happy,
    Asleep,
    Wink,
    Dizzy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrismAccentKind {
    None,
    Dots,
    Zzz,
    Sparkle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrismImpulseKind {
    None,
    Bounce,
    Spin1,
    Spin2,
    Dizzy,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrismMotionInput {
    pub shape: PrismShapeId,
    pub color: PrismColorId,
    pub finish: PrismFinish,
    pub time_sec: f64,
    pub mood: AvatarMood,
    pub activity: Option<AgentStepActivity>,
    pub petting: bool,
    pub pet_side: f64,
    pub pointer_xy: Option<(f64, f64)>,
    pub power_t: Option<f64>,
    pub poke_stage: u8,
    pub seed_hash: u32,
    pub reduced_motion: bool,
}

impl PrismMotionInput {
    pub fn calm(shape: PrismShapeId, color: PrismColorId, time_sec: f64) -> Self {
        Self {
            shape,
            color,
            finish: PrismFinish::SilkyHolo,
            time_sec,
            mood: AvatarMood::Idle,
            activity: None,
            petting: false,
            pet_side: 0.0,
            pointer_xy: None,
            power_t: None,
            poke_stage: 0,
            seed_hash: (shape.index() as u32).wrapping_mul(2_654_435_761) ^ 0x517C_C1B7,
            reduced_motion: false,
        }
    }

    pub fn with_mood(mut self, mood: AvatarMood) -> Self {
        self.mood = mood;
        self
    }

    pub fn with_activity(mut self, activity: Option<AgentStepActivity>) -> Self {
        self.activity = activity;
        self
    }
}

/// Sampled deterministic frame pose for a single Fabushi Prism render pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrismFramePose {
    pub x: f32,
    pub y: f32,
    pub roll_deg: f32,
    pub squash: f32,
    pub spin_rad: f32,
    pub gaze_x: f32,
    pub gaze_y: f32,
    pub blink_closed: f32,
    pub face: PrismEyeFace,
    pub accent: PrismAccentKind,
    pub accent_t: f32,
    pub phase_shift: f32,
    pub tilt_x: f32,
    pub tilt_y: f32,
    pub confetti_t: Option<f32>,
    pub confetti_seed: u32,
}

/// Evaluates deterministic kinematics, gaze, iridescent phase, eye expression, and poke impulses.
pub fn sample_prism_pose(input: &PrismMotionInput) -> PrismFramePose {
    let t = if input.reduced_motion || !input.time_sec.is_finite() {
        0.0
    } else {
        input.time_sec.max(0.0)
    };

    let (base_face, accent) = match input.mood {
        AvatarMood::Connecting => (PrismEyeFace::Think, PrismAccentKind::Dots),
        AvatarMood::Working => match input.activity {
            Some(AgentStepActivity::Searching) => (PrismEyeFace::Curious, PrismAccentKind::None),
            Some(AgentStepActivity::Editing) => (PrismEyeFace::Determined, PrismAccentKind::None),
            _ => (PrismEyeFace::Focus, PrismAccentKind::Dots),
        },
        AvatarMood::Waiting => (PrismEyeFace::Wide, PrismAccentKind::None),
        AvatarMood::Responded => (PrismEyeFace::Happy, PrismAccentKind::Sparkle),
        AvatarMood::Failed => (PrismEyeFace::Worried, PrismAccentKind::None),
        AvatarMood::Asleep => (PrismEyeFace::Asleep, PrismAccentKind::Zzz),
        AvatarMood::Idle => (PrismEyeFace::Neutral, PrismAccentKind::None),
    };

    let mut tx = 0.0_f64;
    let mut ty = 0.0_f64;
    let mut troll = 0.0_f64;
    let mut tsq = 0.0_f64;
    let mut tgx = 0.0_f64;
    let mut tgy = 0.0_f64;
    let mut spin_rad = 0.0_f64;

    if !input.reduced_motion {
        match input.mood {
            AvatarMood::Connecting => {
                troll = (t * 1.4).sin() * 7.0 + 2.8;
                ty = (t * 2.8).sin() * 1.5;
                tgx = (t * 1.4).sin() * 2.4 + 1.4;
                tgy = -3.8;
            }
            AvatarMood::Working => match input.activity {
                Some(AgentStepActivity::Searching) => {
                    tgx = (t * 4.4).sin() * 4.8;
                    troll = (t * 4.4).sin() * 4.2;
                    tx = (t * 4.4).sin() * 2.0;
                }
                _ => {
                    let b = (t * 6.8).sin().abs();
                    ty = -b * 3.8;
                    tsq = (1.0 - b) * 0.075;
                    tgy = 2.2;
                }
            },
            AvatarMood::Waiting => {
                let ph = (t * 0.65).rem_euclid(1.0);
                let hop = if ph < 0.36 {
                    ((ph / 0.36) * std::f64::consts::TAU).sin().abs()
                } else {
                    0.0
                };
                ty = -hop * 8.5;
                tsq = if hop > 0.05 { -0.065 } else { 0.025 };
            }
            AvatarMood::Responded => {
                ty = -(t * 5.2).sin().abs() * 5.4;
                troll = (t * 5.2).sin() * 4.8;
            }
            AvatarMood::Failed => {
                troll = (t * 8.0).sin() * 4.0;
                ty = 1.6;
            }
            AvatarMood::Asleep => {
                ty = 1.8 + (t * 1.6).sin() * 1.3;
                tsq = 0.035 + (t * 1.6).sin() * 0.025;
                troll = -5.5;
            }
            AvatarMood::Idle => {
                if t > 0.0 {
                    ty = (t * 1.8).sin() * 1.1;
                    troll = (t * 1.1).sin() * 1.3;
                }
            }
        }
    }

    let mut ptr_tilt_x = 0.0_f64;
    let mut ptr_tilt_y = 0.0_f64;
    if input.mood != AvatarMood::Asleep
        && let Some((px, py)) = input.pointer_xy
        && px.is_finite()
        && py.is_finite()
    {
        let dist = px.hypot(py);
        let scale = if dist > 1.0 { 1.0 / dist } else { 1.0 };
        ptr_tilt_x = px * scale;
        ptr_tilt_y = py * scale;
        if !input.petting {
            tgx += ptr_tilt_x * 4.6;
            tgy += ptr_tilt_y * 3.6;
            troll += ptr_tilt_x * 3.4;
            tx += ptr_tilt_x * 1.5;
            ty += ptr_tilt_y * 1.2;
        }
    }

    let mut active_face = if input.petting && input.mood != AvatarMood::Asleep {
        tsq += 0.085;
        ty += 2.0;
        troll += input.pet_side.clamp(-1.0, 1.0) * 5.0;
        tgx = 0.0;
        tgy = 0.0;
        PrismEyeFace::Happy
    } else {
        base_face
    };

    let mut confetti_t = None;
    if !input.reduced_motion
        && let Some(pt) = input.power_t.filter(|v| v.is_finite() && *v > 0.0 && *v < 1.0)
    {
        let impulse_kind = if input.poke_stage == 0 {
            PrismImpulseKind::Spin1
        } else {
            match input.poke_stage % 4 {
                1 => PrismImpulseKind::Bounce,
                2 => PrismImpulseKind::Spin1,
                3 => PrismImpulseKind::Spin2,
                _ => PrismImpulseKind::Dizzy,
            }
        };
        match impulse_kind {
            PrismImpulseKind::Bounce => {
                let p = (pt / 0.42).min(1.0);
                let j = (p * std::f64::consts::PI).sin();
                ty -= j * 10.0;
                tsq += if p < 0.2 {
                    0.16 * (1.0 - p / 0.2)
                } else {
                    -j * 0.12
                };
                if p < 0.85 {
                    active_face = PrismEyeFace::Wide;
                }
            }
            PrismImpulseKind::Spin1 | PrismImpulseKind::Spin2 => {
                let turns = if impulse_kind == PrismImpulseKind::Spin2 {
                    2.0
                } else {
                    1.0
                };
                let sp = (pt / 0.58).min(1.0);
                spin_rad = (1.0 - (1.0 - sp).powi(3)) * std::f64::consts::TAU * turns;
                ty -= (sp * std::f64::consts::PI).sin() * 9.5;
                tsq -= (sp * std::f64::consts::PI).sin() * 0.09;
                active_face = PrismEyeFace::Happy;
                confetti_t = Some((pt * PRISM_POWER_DURATION_SEC) as f32);
            }
            PrismImpulseKind::Dizzy => {
                let dec = 1.0 - pt;
                troll += (pt * std::f64::consts::PI * 6.0).sin() * 13.0 * dec;
                tx += (pt * std::f64::consts::PI * 6.0).cos() * 3.5 * dec;
                active_face = PrismEyeFace::Dizzy;
            }
            PrismImpulseKind::None => {}
        }
    }

    let can_blink = !matches!(
        active_face,
        PrismEyeFace::Happy | PrismEyeFace::Asleep | PrismEyeFace::Dizzy
    );
    let blink_closed = if can_blink && !input.reduced_motion && t > 0.0 {
        let cycle = 3.6 + f64::from(input.seed_hash % 17) * 0.11;
        let phase = (t + f64::from(input.seed_hash % 29) * 0.13).rem_euclid(cycle);
        if phase < PRISM_BLINK_DURATION_SEC {
            ((phase / PRISM_BLINK_DURATION_SEC) * std::f64::consts::PI).sin() as f32
        } else {
            0.0
        }
    } else {
        0.0
    };

    let phase_shift = if input.reduced_motion {
        0.08
    } else {
        (0.08 + t * 0.52 + ptr_tilt_x * 0.65 - ptr_tilt_y * 0.55 + spin_rad * 0.9) as f32
    };

    PrismFramePose {
        x: tx as f32,
        y: ty as f32,
        roll_deg: troll as f32,
        squash: (tsq as f32).clamp(-0.32, 0.32),
        spin_rad: spin_rad as f32,
        gaze_x: tgx as f32,
        gaze_y: tgy as f32,
        blink_closed,
        face: active_face,
        accent,
        accent_t: t as f32,
        phase_shift,
        tilt_x: ptr_tilt_x as f32,
        tilt_y: ptr_tilt_y as f32,
        confetti_t,
        confetti_seed: input
            .seed_hash
            .wrapping_add(u32::from(input.poke_stage).wrapping_mul(0x9E37_79B9)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prism_pose_responds_to_mood_gaze_petting_and_poke_stages() {
        let calm = sample_prism_pose(&PrismMotionInput::calm(
            PrismShapeId::Bell,
            PrismColorId::PrismRainbow,
            0.0,
        ));
        assert_eq!(calm.face, PrismEyeFace::Neutral);
        assert_eq!(calm.accent, PrismAccentKind::None);

        let mut pet = PrismMotionInput::calm(PrismShapeId::Bell, PrismColorId::PrismRainbow, 0.5);
        pet.petting = true;
        pet.pet_side = 0.8;
        let pet_pose = sample_prism_pose(&pet);
        assert_eq!(pet_pose.face, PrismEyeFace::Happy);
        assert!(pet_pose.squash > 0.05);

        let mut spin = PrismMotionInput::calm(PrismShapeId::Bell, PrismColorId::PrismRainbow, 0.5);
        spin.power_t = Some(0.3);
        spin.poke_stage = 2;
        let spin_pose = sample_prism_pose(&spin);
        assert!(spin_pose.spin_rad > 1.0);
        assert!(spin_pose.confetti_t.is_some());
        assert_eq!(spin_pose.face, PrismEyeFace::Happy);
    }
}
