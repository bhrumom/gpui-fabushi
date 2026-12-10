//! Pure-Rust specification & calm 2.5D Live2D skeletal motion math for Fabushi's
//! 10 Imperial《山海经》(Classic of Mountains and Seas) Living Avatars.
//!
//! Zero GPUI dependency and `#![forbid(unsafe_code)]`. All timing mirrors the approved
//! calm sovereign rhythm (`shanhaijing_calm_v2.html`):
//! - `Winged` (`phoenix`, `kunpeng`, `qingluan`): asymmetric 4.6s `majestic_wing_curve`,
//!   ~7.5° idle amplitude, aerodynamic wingtip lag, slow silky tail wave.
//! - `Serpent` (`dragon`, `xuanwu`): ~6.5s deep-cloud serpentine wave anchored cleanly
//!   at the neck joint, gentle claw drift, dignified head rise & emote morph.
//! - `Quadruped` (`qilin`, `baihu`, `baize`, `fuzhu`): calm grounded poise breath
//!   (`0.88 rad/s`), subtle mane/flame drift, stately front-leg hoof raise on emote.
//! - `Tailed` (`jiuweihu`): calm breathing torso, independent gentle head tilt,
//!   silky wave mesh radiating smoothly across all nine tails.

use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

use crate::contracts::avatar::{BloubShape, EngineShapeId, PlushState, bloub_avatar_profile};

use super::plush_motion::PlushFrameSample;
use super::plush_renderer::bloub_shape_to_engine;
use super::plush_tint::PlushCharacterId;

pub const SHANHAIJING_BEAST_COUNT: usize = 10;
pub const SHANHAIJING_CLOUD_ASSET: &str = "clouds.webp";
pub const SHANHAIJING_EMOTE_DURATION_SEC: f64 = 3.0;
pub const SHANHAIJING_BLINK_DURATION_SEC: f64 = 0.185;
pub const SHANHAIJING_WING_PERIOD_SEC: f64 = 4.6;
pub const SHANHAIJING_DEFAULT_DEPTH: f64 = 1.25;

/// Skeletal articulation family for each《山海经》beast.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShanhaijingRigKind { Serpent, Winged, Quadruped, Tailed }

impl ShanhaijingRigKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Serpent => "serpent", Self::Winged => "winged",
            Self::Quadruped => "quadruped", Self::Tailed => "tailed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "serpent" => Some(Self::Serpent), "winged" => Some(Self::Winged),
            "quadruped" => Some(Self::Quadruped), "tailed" => Some(Self::Tailed),
            _ => None,
        }
    }
}

/// Canonical identifier for the 10 Imperial《山海经》beasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShanhaijingBeastId {
    Dragon, Phoenix, Qilin, Baihu, Xuanwu, Baize, Jiuweihu, Kunpeng, Qingluan, Fuzhu,
}

impl ShanhaijingBeastId {
    pub const ALL: [Self; SHANHAIJING_BEAST_COUNT] = [
        Self::Dragon, Self::Phoenix, Self::Qilin, Self::Baihu, Self::Xuanwu,
        Self::Baize, Self::Jiuweihu, Self::Kunpeng, Self::Qingluan, Self::Fuzhu,
    ];

    pub const fn index(self) -> usize { self as usize }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dragon => "dragon", Self::Phoenix => "phoenix", Self::Qilin => "qilin",
            Self::Baihu => "baihu", Self::Xuanwu => "xuanwu", Self::Baize => "baize",
            Self::Jiuweihu => "jiuweihu", Self::Kunpeng => "kunpeng",
            Self::Qingluan => "qingluan", Self::Fuzhu => "fuzhu",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dragon" | "qinglong" | "yinglong" | "nexo" => Some(Self::Dragon),
            "phoenix" | "fenghuang" | "cloe" => Some(Self::Phoenix),
            "qilin" | "kirin" | "vita" => Some(Self::Qilin),
            "baihu" | "white_tiger" | "white-tiger" => Some(Self::Baihu),
            "xuanwu" | "black_tortoise" | "black-tortoise" => Some(Self::Xuanwu),
            "baize" | "bai_ze" | "bai-ze" | "yoshi" => Some(Self::Baize),
            "jiuweihu" | "nine_tailed_fox" | "nine-tailed-fox" | "malu" => Some(Self::Jiuweihu),
            "kunpeng" | "kun_peng" | "kun-peng" | "fred" => Some(Self::Kunpeng),
            "qingluan" | "qing_luan" | "qing-luan" => Some(Self::Qingluan),
            "fuzhu" | "fu_zhu" | "fu-zhu" => Some(Self::Fuzhu),
            _ => None,
        }
    }

    /// Maps the 6 named `PlushCharacterId` presets onto their canonical《山海经》beasts.
    pub const fn from_plush_character(character: PlushCharacterId) -> Self {
        match character {
            PlushCharacterId::Nexo => Self::Dragon, PlushCharacterId::Vita => Self::Qilin,
            PlushCharacterId::Cloe => Self::Phoenix, PlushCharacterId::Malu => Self::Jiuweihu,
            PlushCharacterId::Yoshi => Self::Baize, PlushCharacterId::Fred => Self::Kunpeng,
        }
    }

    /// Maps all 14 `EngineShapeId` silhouettes cleanly across all 10《山海经》beasts:
    /// - The 4 shape presets (`squircle`, `nuage`, `fantome`, `poulpe`) resolve to
    ///   `Baihu`, `Xuanwu`, `Qingluan`, `Fuzhu` (aligning with `OPENBOT_PLUSH_AVATAR_PRESETS`).
    /// - All 10 `SEEDED_SUPPORTED_SILHOUETTES` form an exact 1-to-1 bijection onto all 10 beasts.
    pub const fn from_engine_shape(shape: EngineShapeId) -> Self {
        match shape {
            EngineShapeId::Cercle => Self::Dragon, EngineShapeId::Triangle => Self::Phoenix,
            EngineShapeId::Hexagone => Self::Qilin, EngineShapeId::Squircle => Self::Baihu,
            EngineShapeId::Nuage => Self::Xuanwu, EngineShapeId::Capsule => Self::Baize,
            EngineShapeId::Galet => Self::Jiuweihu, EngineShapeId::Pentagone => Self::Kunpeng,
            EngineShapeId::Losange => Self::Qingluan, EngineShapeId::Carre => Self::Fuzhu,
            EngineShapeId::Fantome => Self::Qingluan, EngineShapeId::Poulpe => Self::Fuzhu,
            EngineShapeId::Meduse => Self::Kunpeng, EngineShapeId::Goutte => Self::Jiuweihu,
        }
    }

    pub const fn from_bloub_shape(shape: BloubShape) -> Self {
        Self::from_engine_shape(bloub_shape_to_engine(shape))
    }

    pub const fn resolve(character: Option<PlushCharacterId>, shape: EngineShapeId) -> Self {
        match character { Some(ch) => Self::from_plush_character(ch), None => Self::from_engine_shape(shape) }
    }

    pub fn from_seed(seed: &str) -> Self { Self::from_bloub_shape(bloub_avatar_profile(seed, None, None).shape) }
    pub const fn preset_wire_id(self) -> &'static str { self.spec().preset_wire_id }
    pub const fn label_zh(self) -> &'static str { self.spec().label_zh }
    pub const fn label_en(self) -> &'static str { self.spec().label_en }
    pub const fn spec(self) -> ShanhaijingBeastSpec { SHANHAIJING_SPECS[self.index()] }
}

/// Measured eye anchor in normalized `[0, 1]` avatar coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ShanhaijingEyeSpec {
    pub x: f64,
    pub y: f64,
    pub rx: f64,
    pub ry: f64,
    pub iris_rgb: [u8; 3],
    pub lid_rgb: [u8; 3],
    pub slit: bool,
}

const fn eye(
    x: f64, y: f64, rx: f64, ry: f64, iris_rgb: [u8; 3], lid_rgb: [u8; 3], slit: bool,
) -> ShanhaijingEyeSpec {
    ShanhaijingEyeSpec { x, y, rx, ry, iris_rgb, lid_rgb, slit }
}

/// Anatomical joint pivots in normalized `[0, 1]` avatar coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ShanhaijingRigPivots {
    pub neck_x: f64,
    pub head: (f64, f64),
    pub claw: (f64, f64),
    pub wing_l: (f64, f64),
    pub wing_r: (f64, f64),
    pub tail: (f64, f64),
    pub torso: (f64, f64),
    pub leg_l: (f64, f64),
    pub leg_r: (f64, f64),
}

impl ShanhaijingRigPivots {
    pub const DEFAULT_SERPENT: Self = Self {
        neck_x: 0.46, head: (0.46, 0.36), claw: (0.65, 0.74),
        wing_l: (0.45, 0.44), wing_r: (0.56, 0.45), tail: (0.50, 0.62),
        torso: (0.50, 0.50), leg_l: (0.33, 0.56), leg_r: (0.46, 0.56),
    };
    pub const DEFAULT_WINGED: Self = Self {
        neck_x: 0.50, head: (0.50, 0.52), claw: (0.50, 0.70),
        wing_l: (0.45, 0.44), wing_r: (0.56, 0.45), tail: (0.40, 0.62),
        torso: (0.50, 0.50), leg_l: (0.33, 0.56), leg_r: (0.46, 0.56),
    };
    pub const DEFAULT_QUADRUPED: Self = Self {
        neck_x: 0.42, head: (0.38, 0.45), claw: (0.65, 0.74),
        wing_l: (0.45, 0.44), wing_r: (0.56, 0.45), tail: (0.72, 0.58),
        torso: (0.68, 0.72), leg_l: (0.33, 0.56), leg_r: (0.46, 0.56),
    };
    pub const DEFAULT_TAILED: Self = Self {
        neck_x: 0.48, head: (0.48, 0.36), claw: (0.50, 0.70),
        wing_l: (0.45, 0.44), wing_r: (0.56, 0.45), tail: (0.50, 0.62),
        torso: (0.50, 0.58), leg_l: (0.38, 0.64), leg_r: (0.58, 0.64),
    };
}

/// Relative WebP part filenames inside `assets/shanhaijing_avatars/<beast>/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShanhaijingBeastParts {
    pub bg: &'static str,
    pub thumb: &'static str,
    pub body: Option<&'static str>,
    pub body_emote: Option<&'static str>,
    pub torso: Option<&'static str>,
    pub head: Option<&'static str>,
    pub head_emote: Option<&'static str>,
    pub claw: Option<&'static str>,
    pub wing_l: Option<&'static str>,
    pub wing_r: Option<&'static str>,
    pub tail: Option<&'static str>,
    pub leg_l: Option<&'static str>,
    pub leg_r: Option<&'static str>,
}

const EMPTY_PARTS: ShanhaijingBeastParts = ShanhaijingBeastParts {
    bg: "bg.webp", thumb: "thumb.webp", body: None, body_emote: None, torso: None,
    head: None, head_emote: None, claw: None, wing_l: None, wing_r: None,
    tail: None, leg_l: None, leg_r: None,
};
const SERPENT_PARTS: ShanhaijingBeastParts = ShanhaijingBeastParts {
    body: Some("body.webp"), head: Some("head.webp"),
    head_emote: Some("head_emote.webp"), claw: Some("claw.webp"), ..EMPTY_PARTS
};
const WINGED_FULL_PARTS: ShanhaijingBeastParts = ShanhaijingBeastParts {
    body: Some("body.webp"), body_emote: Some("body_emote.webp"),
    wing_l: Some("wing_l.webp"), wing_r: Some("wing_r.webp"),
    tail: Some("tail.webp"), ..EMPTY_PARTS
};
const WINGED_NO_EMOTE_PARTS: ShanhaijingBeastParts = ShanhaijingBeastParts {
    body_emote: None, ..WINGED_FULL_PARTS
};
const WINGED_NO_TAIL_PARTS: ShanhaijingBeastParts = ShanhaijingBeastParts {
    body_emote: None, tail: None, ..WINGED_FULL_PARTS
};
const QUADRUPED_PARTS: ShanhaijingBeastParts = ShanhaijingBeastParts {
    torso: Some("torso.webp"), head: Some("head.webp"),
    leg_l: Some("leg_l.webp"), leg_r: Some("leg_r.webp"), ..EMPTY_PARTS
};
const TAILED_PARTS: ShanhaijingBeastParts = ShanhaijingBeastParts {
    body: Some("body.webp"), head: Some("head.webp"), tail: Some("tail.webp"), ..EMPTY_PARTS
};

/// Complete static specification for one《山海经》living avatar beast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShanhaijingBeastSpec {
    pub id: ShanhaijingBeastId,
    pub rig_kind: ShanhaijingRigKind,
    pub label_zh: &'static str,
    pub label_en: &'static str,
    pub preset_wire_id: &'static str,
    pub glow_rgb: [u8; 3],
    pub eyes: &'static [ShanhaijingEyeSpec],
    pub pivots: ShanhaijingRigPivots,
    pub parts: ShanhaijingBeastParts,
}

const fn beast_spec(
    id: ShanhaijingBeastId,
    rig_kind: ShanhaijingRigKind,
    label_zh: &'static str,
    label_en: &'static str,
    preset_wire_id: &'static str,
    glow_rgb: [u8; 3],
    eyes: &'static [ShanhaijingEyeSpec],
    pivots: ShanhaijingRigPivots,
    parts: ShanhaijingBeastParts,
) -> ShanhaijingBeastSpec {
    ShanhaijingBeastSpec { id, rig_kind, label_zh, label_en, preset_wire_id, glow_rgb, eyes, pivots, parts }
}

const DRAGON_EYES: [ShanhaijingEyeSpec; 2] = [
    eye(0.352, 0.340, 0.015, 0.0135, [0xFF, 0xE5, 0x66], [0x3A, 0x82, 0xA0], true),
    eye(0.430, 0.337, 0.018, 0.0145, [0xFF, 0xE5, 0x66], [0x3A, 0x82, 0xA0], true),
];
const PHOENIX_EYES: [ShanhaijingEyeSpec; 1] = [
    eye(0.539, 0.276, 0.0125, 0.0095, [0xFF, 0xB8, 0x4D], [0xC8, 0x4B, 0x36], false),
];
const QILIN_EYES: [ShanhaijingEyeSpec; 2] = [
    eye(0.441, 0.279, 0.0145, 0.0105, [0xB8, 0xFF, 0x78], [0x48, 0x86, 0x68], true),
    eye(0.505, 0.277, 0.0095, 0.0092, [0xB8, 0xFF, 0x78], [0x48, 0x86, 0x68], true),
];
const BAIHU_EYES: [ShanhaijingEyeSpec; 2] = [
    eye(0.283, 0.285, 0.0110, 0.0095, [112, 240, 255], [232, 230, 222], false),
    eye(0.356, 0.285, 0.0135, 0.0100, [112, 240, 255], [232, 230, 222], false),
];
const XUANWU_EYES: [ShanhaijingEyeSpec; 1] = [
    eye(0.467, 0.234, 0.0135, 0.0110, [255, 201, 71], [46, 134, 140], true),
];
const BAIZE_EYES: [ShanhaijingEyeSpec; 2] = [
    eye(0.379, 0.314, 0.0140, 0.0095, [156, 242, 168], [236, 238, 232], true),
    eye(0.438, 0.314, 0.0110, 0.0095, [156, 242, 168], [236, 238, 232], true),
];
const JIUWEIHU_EYES: [ShanhaijingEyeSpec; 2] = [
    eye(0.450, 0.413, 0.0145, 0.0095, [255, 194, 74], [240, 228, 224], true),
    eye(0.509, 0.417, 0.0110, 0.0090, [255, 194, 74], [240, 228, 224], true),
];
const KUNPENG_EYES: [ShanhaijingEyeSpec; 1] = [
    eye(0.520, 0.314, 0.0115, 0.0085, [255, 200, 74], [40, 84, 138], false),
];
const QINGLUAN_EYES: [ShanhaijingEyeSpec; 1] = [
    eye(0.540, 0.281, 0.0115, 0.0085, [166, 240, 124], [60, 150, 138], false),
];
const FUZHU_EYES: [ShanhaijingEyeSpec; 2] = [
    eye(0.394, 0.354, 0.0125, 0.0095, [92, 216, 255], [238, 240, 244], false),
    eye(0.453, 0.354, 0.0085, 0.0090, [92, 216, 255], [238, 240, 244], false),
];

const BAIHU_PIVOTS: ShanhaijingRigPivots = ShanhaijingRigPivots {
    neck_x: 0.36, torso: (0.68, 0.74), head: (0.36, 0.44),
    leg_l: (0.30, 0.60), leg_r: (0.45, 0.60), tail: (0.76, 0.56),
    ..ShanhaijingRigPivots::DEFAULT_QUADRUPED
};
const XUANWU_PIVOTS: ShanhaijingRigPivots = ShanhaijingRigPivots {
    neck_x: 0.50, head: (0.50, 0.20), claw: (0.53, 0.76),
    ..ShanhaijingRigPivots::DEFAULT_SERPENT
};
const BAIZE_PIVOTS: ShanhaijingRigPivots = ShanhaijingRigPivots {
    neck_x: 0.38, torso: (0.68, 0.72), head: (0.38, 0.44),
    leg_l: (0.35, 0.56), leg_r: (0.45, 0.57), tail: (0.76, 0.55),
    ..ShanhaijingRigPivots::DEFAULT_QUADRUPED
};
const JIUWEIHU_PIVOTS: ShanhaijingRigPivots = ShanhaijingRigPivots {
    neck_x: 0.45, torso: (0.48, 0.65), head: (0.45, 0.48), tail: (0.49, 0.68),
    ..ShanhaijingRigPivots::DEFAULT_TAILED
};
const KUNPENG_PIVOTS: ShanhaijingRigPivots = ShanhaijingRigPivots {
    neck_x: 0.50, head: (0.50, 0.48), wing_l: (0.42, 0.39), wing_r: (0.62, 0.42), tail: (0.46, 0.72),
    ..ShanhaijingRigPivots::DEFAULT_WINGED
};
const QINGLUAN_PIVOTS: ShanhaijingRigPivots = ShanhaijingRigPivots {
    neck_x: 0.51, head: (0.51, 0.48), wing_l: (0.46, 0.45), wing_r: (0.57, 0.45), tail: (0.40, 0.62),
    ..ShanhaijingRigPivots::DEFAULT_WINGED
};
const FUZHU_PIVOTS: ShanhaijingRigPivots = ShanhaijingRigPivots {
    neck_x: 0.41, torso: (0.66, 0.70), head: (0.40, 0.44),
    leg_l: (0.39, 0.56), leg_r: (0.47, 0.57), tail: (0.73, 0.46),
    ..ShanhaijingRigPivots::DEFAULT_QUADRUPED
};

/// Canonical specification table for all 10《山海经》beasts (indexed by `ShanhaijingBeastId::index`).
pub const SHANHAIJING_SPECS: [ShanhaijingBeastSpec; SHANHAIJING_BEAST_COUNT] = [
    beast_spec(ShanhaijingBeastId::Dragon, ShanhaijingRigKind::Serpent, "青龙 · 应龙", "Azure Dragon", "plush:nexo", [64, 196, 255], &DRAGON_EYES, ShanhaijingRigPivots::DEFAULT_SERPENT, SERPENT_PARTS),
    beast_spec(ShanhaijingBeastId::Phoenix, ShanhaijingRigKind::Winged, "盛世 · 凤凰", "Imperial Phoenix", "plush:cloe", [255, 152, 102], &PHOENIX_EYES, ShanhaijingRigPivots::DEFAULT_WINGED, WINGED_FULL_PARTS),
    beast_spec(ShanhaijingBeastId::Qilin, ShanhaijingRigKind::Quadruped, "瑞兽 · 麒麟", "Jade Qilin", "plush:vita", [88, 232, 162], &QILIN_EYES, ShanhaijingRigPivots::DEFAULT_QUADRUPED, QUADRUPED_PARTS),
    beast_spec(ShanhaijingBeastId::Baihu, ShanhaijingRigKind::Quadruped, "西方 · 白虎", "White Tiger", "plush:squircle", [168, 224, 255], &BAIHU_EYES, BAIHU_PIVOTS, QUADRUPED_PARTS),
    beast_spec(ShanhaijingBeastId::Xuanwu, ShanhaijingRigKind::Serpent, "北方 · 玄武", "Black Tortoise & Serpent", "plush:nuage", [56, 212, 218], &XUANWU_EYES, XUANWU_PIVOTS, SERPENT_PARTS),
    beast_spec(ShanhaijingBeastId::Baize, ShanhaijingRigKind::Quadruped, "东望 · 白泽", "Celestial Bai Ze", "plush:yoshi", [132, 236, 198], &BAIZE_EYES, BAIZE_PIVOTS, QUADRUPED_PARTS),
    beast_spec(ShanhaijingBeastId::Jiuweihu, ShanhaijingRigKind::Tailed, "青丘 · 九尾狐", "Nine-Tailed Spirit Fox", "plush:malu", [255, 162, 196], &JIUWEIHU_EYES, JIUWEIHU_PIVOTS, TAILED_PARTS),
    beast_spec(ShanhaijingBeastId::Kunpeng, ShanhaijingRigKind::Winged, "北冥 · 鲲鹏", "Celestial Kunpeng", "plush:fred", [110, 186, 255], &KUNPENG_EYES, KUNPENG_PIVOTS, WINGED_NO_TAIL_PARTS),
    beast_spec(ShanhaijingBeastId::Qingluan, ShanhaijingRigKind::Winged, "瑶池 · 青鸾", "Jade Qingluan", "plush:fantome", [76, 224, 192], &QINGLUAN_EYES, QINGLUAN_PIVOTS, WINGED_NO_EMOTE_PARTS),
    beast_spec(ShanhaijingBeastId::Fuzhu, ShanhaijingRigKind::Quadruped, "白玉 · 夫诸", "Four-Horned Divine Stag Fuzhu", "plush:poulpe", [164, 218, 255], &FUZHU_EYES, FUZHU_PIVOTS, QUADRUPED_PARTS),
];

/// Input parameters for evaluating a《山海经》avatar pose at a given instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShanhaijingMotionInput {
    pub beast: ShanhaijingBeastId,
    pub time_sec: f64,
    pub emote_k: f64,
    pub pointer_xy: Option<(f64, f64)>,
    pub depth: f64,
    pub is_hero: bool,
    pub asleep: bool,
    pub thinking: bool,
    pub notify: bool,
    pub failed: bool,
    pub reduced_motion: bool,
}

impl ShanhaijingMotionInput {
    pub const fn calm(beast: ShanhaijingBeastId, time_sec: f64, is_hero: bool) -> Self {
        Self {
            beast, time_sec, emote_k: 0.0, pointer_xy: None,
            depth: SHANHAIJING_DEFAULT_DEPTH, is_hero,
            asleep: false, thinking: false, notify: false, failed: false, reduced_motion: false,
        }
    }

    /// Maps an existing `PlushFrameSample` onto a《山海经》motion input without breaking
    /// legacy `PlushFeltRenderer` or `fabushi_ui_specs` contracts.
    pub fn from_plush_sample(sample: &PlushFrameSample, pixel_size: u32) -> Self {
        let beast = ShanhaijingBeastId::resolve(sample.character, sample.shape);
        let t = if sample.time_sec.is_finite() { sample.time_sec.max(0.0) } else { 0.0 };
        let is_hero = pixel_size >= 112;
        let asleep = sample.state == PlushState::Asleep;
        let thinking = sample.state == PlushState::Thinking;
        let notify = sample.state == PlushState::Notify || sample.notif_ball.is_some();
        let failed = sample.state == PlushState::Failed;
        let reduced_motion = t <= 1e-6
            || ((t - sample.state.frozen_pose_time()).abs() < 1e-9
                && (sample.breath_sy - 1.0).abs() < 1e-9
                && !thinking);

        let emote_k = match sample.state {
            PlushState::Wink | PlushState::Wide => 0.78,
            PlushState::Thinking => {
                if reduced_motion { 0.22 } else { 0.22 + 0.16 * (t * 0.65).sin().max(0.0) }
            }
            PlushState::Notify => 0.24,
            _ => 0.0,
        };
        let pointer_xy = if !asleep
            && !thinking
            && (sample.gaze.yaw.abs() > 1.5 || sample.gaze.pitch.abs() > 1.5)
        {
            Some((
                ((sample.gaze.yaw + 26.0) / 16.0).clamp(-1.0, 1.0),
                ((10.0 - sample.gaze.pitch) / 13.0).clamp(-1.0, 1.0),
            ))
        } else {
            None
        };
        Self {
            beast, time_sec: t, emote_k, pointer_xy,
            depth: SHANHAIJING_DEFAULT_DEPTH, is_hero,
            asleep, thinking, notify, failed, reduced_motion,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShanhaijingSerpentPose {
    pub wave_amp: f64,
    pub wave_speed: f64,
    pub body_y: f64,
    pub roar_amt: f64,
    pub claw_angle: f64,
    pub head_angle: f64,
    pub head_y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShanhaijingWingedPose {
    pub wing_l_angle: f64,
    pub wing_r_angle: f64,
    pub tip_flex: f64,
    pub recoil_y: f64,
    pub sing_amt: f64,
    pub tail_sway: f64,
    pub tail_amp: f64,
    pub tail_speed: f64,
    pub body_nod_angle: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShanhaijingQuadrupedPose {
    pub torso_pitch: f64,
    pub torso_y: f64,
    pub leg_l_angle: f64,
    pub leg_r_angle: f64,
    pub head_angle: f64,
    pub flame_intensity: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShanhaijingTailedPose {
    pub body_y: f64,
    pub body_sy: f64,
    pub tail_sway: f64,
    pub tail_amp: f64,
    pub tail_speed: f64,
    pub head_angle: f64,
    pub head_y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShanhaijingRigPose {
    Serpent(ShanhaijingSerpentPose),
    Winged(ShanhaijingWingedPose),
    Quadruped(ShanhaijingQuadrupedPose),
    Tailed(ShanhaijingTailedPose),
}

/// Complete deterministic pose snapshot for rendering one《山海经》avatar frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShanhaijingFramePose {
    pub beast: ShanhaijingBeastId,
    pub time_sec: f64,
    pub emote_k: f64,
    pub blink_amt: f64,
    pub cur_x: f64,
    pub cur_y: f64,
    pub pointer_active: bool,
    pub gaze_x: f64,
    pub gaze_y: f64,
    pub iris_pulse: f64,
    pub parallax_x: f64,
    pub parallax_y: f64,
    pub bg_offset_x: f64,
    pub bg_offset_y: f64,
    pub bg_scale: f64,
    pub fg_offset_x: f64,
    pub fg_offset_y: f64,
    pub cloud_offset_x: f64,
    pub cloud_offset_y: f64,
    pub cloud_scale: f64,
    pub cloud_alpha: f64,
    pub foil_center_x: f64,
    pub foil_center_y: f64,
    pub foil_alpha: f64,
    pub rim_glow_rgb: [u8; 3],
    pub rim_glow_alpha: f64,
    pub rig: ShanhaijingRigPose,
    pub asleep: bool,
    pub notify: bool,
    pub failed: bool,
    pub thinking: bool,
}

#[inline]
pub fn shanhaijing_clamp01(v: f64) -> f64 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

/// Standard Hermite smoothstep matching `smoothstep(a, b, x)` in `shanhaijing_calm_v2.html`.
#[inline]
pub fn shanhaijing_smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = shanhaijing_clamp01((x - edge0) / (edge1 - edge0).max(1e-9));
    t * t * (3.0 - 2.0 * t)
}

/// Asymmetric majestic 4.6s soaring wing curve (`majesticWingCurve` in `shanhaijing_calm_v2.html`).
pub fn majestic_wing_curve(sec: f64, period_sec: f64) -> f64 {
    let period = if period_sec.is_finite() && period_sec > 1e-6 {
        period_sec
    } else {
        SHANHAIJING_WING_PERIOD_SEC
    };
    let s = if sec.is_finite() { sec } else { 0.0 };
    let p = ((s % period) + period) % period / period;
    if p < 0.42 {
        shanhaijing_smoothstep(0.0, 0.42, p)
    } else if p < 0.54 {
        1.0
    } else if p < 0.82 {
        1.0 - 1.35 * shanhaijing_smoothstep(0.54, 0.82, p)
    } else {
        -0.35 * (1.0 - shanhaijing_smoothstep(0.82, 1.0, p))
    }
}

/// Smooth sovereign emote envelope (`0 -> 1 -> 0` over `duration_sec`, default `3.0s`).
pub fn shanhaijing_emote_envelope(elapsed_sec: f64, duration_sec: f64) -> f64 {
    if !elapsed_sec.is_finite() || !duration_sec.is_finite() || duration_sec <= 1e-6 {
        return 0.0;
    }
    if elapsed_sec <= 0.0 || elapsed_sec >= duration_sec {
        return 0.0;
    }
    let u = elapsed_sec / duration_sec;
    shanhaijing_smoothstep(0.0, 0.32, u) * (1.0 - shanhaijing_smoothstep(0.66, 1.0, u))
}

/// Organic deterministic blink envelope (`0..=1`) with inter-blink spacing strictly in `3.4..=5.8s`.
pub fn shanhaijing_blink_amount(
    sec: f64,
    beast_index: usize,
    asleep: bool,
    reduced_motion: bool,
) -> f64 {
    if asleep {
        return 1.0;
    }
    if reduced_motion || !sec.is_finite() || sec <= 0.0 {
        return 0.0;
    }
    const SLOT_SEC: f64 = 4.6;
    let shifted = sec + (beast_index as f64) * 0.73;
    let slot = (shifted / SLOT_SEC).floor() as u64;
    let in_slot = shifted - (slot as f64) * SLOT_SEC;
    let mut hash = slot
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ ((beast_index as u64).wrapping_add(1).wrapping_mul(0x517c_c1b7_2722_0a95));
    hash ^= hash >> 30;
    hash = hash.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let frac = ((hash >> 40) as f64) / ((1_u64 << 24) as f64);
    let blink_start = 1.1 + frac * 1.2;
    let dt = in_slot - blink_start;
    if dt >= 0.0 && dt <= SHANHAIJING_BLINK_DURATION_SEC {
        ((dt / SHANHAIJING_BLINK_DURATION_SEC) * PI).sin().clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Evaluates the complete calm 2.5D skeletal + eye + parallax + SIR foil pose for one frame.
pub fn sample_shanhaijing_pose(input: &ShanhaijingMotionInput) -> ShanhaijingFramePose {
    let spec = input.beast.spec();
    let idx = input.beast.index();
    let idx_f = idx as f64;
    let sec = if input.reduced_motion || !input.time_sec.is_finite() {
        0.0
    } else {
        input.time_sec.max(0.0)
    };
    let emote_k = if input.reduced_motion || input.asleep {
        0.0
    } else {
        shanhaijing_clamp01(input.emote_k)
    };
    let blink_amt = shanhaijing_blink_amount(sec, idx, input.asleep, input.reduced_motion);

    let (cur_x, cur_y, gaze_x, gaze_y, pointer_active) = if let Some((px, py)) = input.pointer_xy {
        let cx = if px.is_finite() { px.clamp(-1.0, 1.0) } else { 0.0 };
        let cy = if py.is_finite() { py.clamp(-1.0, 1.0) } else { 0.0 };
        (cx, cy, cx * 0.82, cy * 0.62, true)
    } else if input.reduced_motion || input.asleep {
        (0.0, 0.0, 0.0, 0.0, false)
    } else {
        (
            (sec * 0.28 + idx_f * 0.7).sin() * 0.12,
            (sec * 0.42 + idx_f * 0.5).sin() * 0.07,
            (sec * 0.38 + idx_f * 2.1).sin() * 0.45,
            (sec * 0.52 + idx_f * 1.5).sin() * 0.22,
            false,
        )
    };

    let depth = if input.depth.is_finite() {
        input.depth.clamp(0.2, 2.0)
    } else {
        SHANHAIJING_DEFAULT_DEPTH
    };
    let p_span = (if input.is_hero { 0.040 } else { 0.030 }) * depth;
    let parallax_x = cur_x * p_span;
    let parallax_y = cur_y * p_span;
    let iris_pulse = (0.18 + 0.10 * (sec * 1.4).sin()) * (1.0 - blink_amt);

    let rig = match spec.rig_kind {
        ShanhaijingRigKind::Serpent => {
            let roar_amt = shanhaijing_smoothstep(0.12, 0.42, emote_k);
            let m = if input.reduced_motion { 0.0 } else { 1.0 };
            ShanhaijingRigPose::Serpent(ShanhaijingSerpentPose {
                wave_amp: (0.010 + emote_k * 0.008) * m,
                wave_speed: 0.85,
                body_y: ((sec * 0.95).sin() * 0.008 - emote_k * 0.014) * m,
                roar_amt,
                claw_angle: ((sec * 0.95 + 0.9).sin() * 0.045 - emote_k * 0.20) * m,
                head_angle: ((sec * 0.75 + 0.4).sin() * 0.028 - roar_amt * 0.09 + cur_x * 0.035) * m,
                head_y: ((sec * 0.95 - 0.4).sin() * 0.005 - roar_amt * 0.014) * m,
            })
        }
        ShanhaijingRigKind::Winged => {
            let m = if input.reduced_motion { 0.0 } else { 1.0 };
            let (w_now, w_vel) = if input.reduced_motion {
                (0.0, 0.0)
            } else {
                let now_v = majestic_wing_curve(sec, SHANHAIJING_WING_PERIOD_SEC);
                let prev_v = majestic_wing_curve(sec - 0.06, SHANHAIJING_WING_PERIOD_SEC);
                (now_v, (now_v - prev_v) / 0.06)
            };
            let spread = w_now * 0.13 + emote_k * 0.16;
            let sing_amt = shanhaijing_smoothstep(0.18, 0.52, emote_k);
            ShanhaijingRigPose::Winged(ShanhaijingWingedPose {
                wing_l_angle: spread,
                wing_r_angle: -spread,
                tip_flex: (w_vel * 0.022).clamp(-0.04, 0.04),
                recoil_y: -w_now * 0.009 - emote_k * 0.012,
                sing_amt,
                tail_sway: (sec * 0.85 - 0.8).sin() * 0.032 * m,
                tail_amp: (0.013 + emote_k * 0.007) * m,
                tail_speed: 1.35,
                body_nod_angle: ((sec * 0.85).sin() * 0.020 - sing_amt * 0.070 + cur_x * 0.025) * m,
            })
        }
        ShanhaijingRigKind::Quadruped => {
            let m = if input.reduced_motion { 0.0 } else { 1.0 };
            let breath = (sec * 0.88).sin() * m;
            let rear_amt = emote_k * 0.62;
            ShanhaijingRigPose::Quadruped(ShanhaijingQuadrupedPose {
                torso_pitch: -rear_amt * 0.16 + breath * 0.008,
                torso_y: -rear_amt * 0.036 + breath * 0.004,
                leg_l_angle: breath * 0.028 - rear_amt * 0.42,
                leg_r_angle: -rear_amt * 0.28,
                head_angle: ((sec * 0.72 - 0.5).sin() * 0.026 + rear_amt * 0.11 + cur_x * 0.035) * m,
                flame_intensity: (1.0 + emote_k * 0.45) * m,
            })
        }
        ShanhaijingRigKind::Tailed => {
            let m = if input.reduced_motion { 0.0 } else { 1.0 };
            let breath = (sec * 0.86).sin() * m;
            ShanhaijingRigPose::Tailed(ShanhaijingTailedPose {
                body_y: breath * 0.005 - emote_k * 0.010,
                body_sy: 1.0 + breath * 0.009,
                tail_sway: ((sec * 0.78 - 0.6).sin() * 0.030 + emote_k * 0.045) * m,
                tail_amp: (0.014 + emote_k * 0.008) * m,
                tail_speed: 1.25,
                head_angle: ((sec * 0.70 - 0.3).sin() * 0.032 + emote_k * 0.055 + cur_x * 0.040) * m,
                head_y: ((sec * 0.86 - 0.35).sin() * 0.004 - emote_k * 0.008) * m,
            })
        }
    };

    let cloud_drift = if input.reduced_motion { 0.0 } else { (sec * 0.32 + idx_f * 1.3).sin() * 0.018 };
    let foil_alpha = if input.asleep { 0.06 } else if pointer_active { 0.34 } else { 0.16 + emote_k * 0.12 };
    let rim_glow_rgb = if input.failed { [253, 47, 59] } else { spec.glow_rgb };
    let rim_glow_alpha = if input.asleep {
        0.22
    } else if input.thinking {
        0.44 + 0.14 * (sec * 1.6).sin().abs()
    } else if pointer_active || emote_k > 0.05 {
        0.52
    } else {
        0.40
    };

    ShanhaijingFramePose {
        beast: input.beast, time_sec: sec, emote_k, blink_amt,
        cur_x, cur_y, pointer_active, gaze_x, gaze_y, iris_pulse,
        parallax_x, parallax_y,
        bg_offset_x: -parallax_x * 0.85, bg_offset_y: -parallax_y * 0.85, bg_scale: 1.24,
        fg_offset_x: parallax_x * 1.05, fg_offset_y: parallax_y * 1.05,
        cloud_offset_x: parallax_x * 1.45 + cloud_drift,
        cloud_offset_y: parallax_y * 1.25 + 0.04,
        cloud_scale: 1.16, cloud_alpha: 0.76,
        foil_center_x: 0.5 + cur_x * 0.55, foil_center_y: 0.5 + cur_y * 0.55, foil_alpha,
        rim_glow_rgb, rim_glow_alpha, rig,
        asleep: input.asleep, notify: input.notify, failed: input.failed, thinking: input.thinking,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use crate::contracts::avatar::SEEDED_SUPPORTED_SILHOUETTES;

    #[test]
    fn all_ten_presets_and_seeded_shapes_cover_all_ten_beasts_bijectively() {
        let seeded: HashSet<_> = SEEDED_SUPPORTED_SILHOUETTES
            .iter()
            .copied()
            .map(ShanhaijingBeastId::from_bloub_shape)
            .collect();
        assert_eq!(seeded.len(), SHANHAIJING_BEAST_COUNT);
        assert_eq!(ShanhaijingBeastId::from_plush_character(PlushCharacterId::Nexo), ShanhaijingBeastId::Dragon);
        assert_eq!(ShanhaijingBeastId::from_plush_character(PlushCharacterId::Vita), ShanhaijingBeastId::Qilin);
        assert_eq!(ShanhaijingBeastId::from_plush_character(PlushCharacterId::Cloe), ShanhaijingBeastId::Phoenix);
        assert_eq!(ShanhaijingBeastId::from_plush_character(PlushCharacterId::Malu), ShanhaijingBeastId::Jiuweihu);
        assert_eq!(ShanhaijingBeastId::from_plush_character(PlushCharacterId::Yoshi), ShanhaijingBeastId::Baize);
        assert_eq!(ShanhaijingBeastId::from_plush_character(PlushCharacterId::Fred), ShanhaijingBeastId::Kunpeng);
        assert_eq!(ShanhaijingBeastId::from_engine_shape(EngineShapeId::Squircle), ShanhaijingBeastId::Baihu);
        assert_eq!(ShanhaijingBeastId::from_engine_shape(EngineShapeId::Nuage), ShanhaijingBeastId::Xuanwu);
        assert_eq!(ShanhaijingBeastId::from_engine_shape(EngineShapeId::Fantome), ShanhaijingBeastId::Qingluan);
        assert_eq!(ShanhaijingBeastId::from_engine_shape(EngineShapeId::Poulpe), ShanhaijingBeastId::Fuzhu);
    }

    #[test]
    fn majestic_wing_curve_and_calm_poses_stay_bounded() {
        assert!((majestic_wing_curve(0.0, 4.6) - 0.0).abs() < 1e-6);
        assert!((majestic_wing_curve(2.2, 4.6) - 1.0).abs() < 1e-6);
        assert!((majestic_wing_curve(3.772, 4.6) - (-0.35)).abs() < 1e-3);
        for beast in ShanhaijingBeastId::ALL {
            let mut input = ShanhaijingMotionInput::calm(beast, 1.8, true);
            input.emote_k = shanhaijing_emote_envelope(1.2, SHANHAIJING_EMOTE_DURATION_SEC);
            let pose = sample_shanhaijing_pose(&input);
            assert!(pose.emote_k > 0.9);
            assert!((0.0..=1.0).contains(&pose.blink_amt));
            let mut asleep_in = input;
            asleep_in.asleep = true;
            let asleep_pose = sample_shanhaijing_pose(&asleep_in);
            assert!((asleep_pose.blink_amt - 1.0).abs() < 1e-9);
            assert_eq!(asleep_pose.emote_k, 0.0);
        }
    }
}
