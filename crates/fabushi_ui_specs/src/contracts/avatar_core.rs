//! 1:1 Bloub & Plush Bot Avatar contracts, UTF-16 32-bit FNV-1a resolver, hues, moods, and image guards.
//! Mirrors `packages/brand/src/bloub-avatar.ts`, `bloub-avatar-motion.ts`,
//! `packages/ui/src/features/agents/{agent-avatar-mood.ts,AgentAvatar.tsx}`,
//! `packages/contracts/src/{ipc-agent-identity.ts,avatar-images.ts}`, and `@norbert_bodziony/bloub@0.7.0`.

use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AvatarContractError {
    NoSeedForFace,
    InvalidHue(u16),
}

impl fmt::Display for AvatarContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSeedForFace => f.write_str("No avatar seed draws this face."),
            Self::InvalidHue(h) => write!(f, "Invalid avatar hue: {h}"),
        }
    }
}

impl std::error::Error for AvatarContractError {}

pub const FNV1A_32_OFFSET_BASIS: u32 = 0x811c_9dc5;
pub const FNV1A_32_PRIME: u32 = 0x0100_0193;
pub const FACE_SEED_TRIES: u32 = 10_000;
pub const WORKING_FACE_MIN_MS: u32 = 700;
pub const WORKING_FACE_MAX_MS: u32 = 3_200;
pub const ACTIVITY_HOLD_MS: u32 = 1_400;
pub const PHOTO_BREATHE: f64 = 0.03;

/// Exact 32-bit FNV-1a over UTF-16 code units matching JS `Math.imul(hash ^ value.charCodeAt(i), 0x01000193) >>> 0`.
/// Does NOT apply any `"openbot"` fallback on empty `""` (`"" -> 0x811c9dc5`).
#[inline]
pub fn fnv1a_utf16_32(value: &str) -> u32 {
    let mut hash = FNV1A_32_OFFSET_BASIS;
    for unit in value.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(FNV1A_32_PRIME);
    }
    hash
}

#[inline]
pub fn stable_index(value: &str, length: usize) -> usize {
    assert!(length > 0, "Bloub avatar options are empty.");
    (fnv1a_utf16_32(value) as usize) % length
}

#[inline]
pub fn avatar_animation_phase(seed: &str) -> f64 {
    (f64::from(fnv1a_utf16_32(seed)) / 4_294_967_296.0) * 1.4
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AvatarStyle {
    Plush,
    Flat,
}

impl AvatarStyle {
    pub const ALL: [Self; 2] = [Self::Plush, Self::Flat];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plush => "plush",
            Self::Flat => "flat",
        }
    }

    pub const fn seed_segment(self) -> &'static str {
        match self {
            Self::Plush => "face",
            Self::Flat => "flat",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "plush" => Some(Self::Plush),
            "flat" => Some(Self::Flat),
            _ => None,
        }
    }
}

/// All 14 `@norbert_bodziony/bloub@0.7.0` engine silhouettes (`ShapeId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineShapeId {
    Cercle,
    Galet,
    Squircle,
    Capsule,
    Triangle,
    Hexagone,
    Nuage,
    Goutte,
    Carre,
    Losange,
    Pentagone,
    Fantome,
    Meduse,
    Poulpe,
}

impl EngineShapeId {
    pub const ALL: [Self; 14] = [
        Self::Cercle,
        Self::Galet,
        Self::Squircle,
        Self::Capsule,
        Self::Triangle,
        Self::Hexagone,
        Self::Nuage,
        Self::Goutte,
        Self::Carre,
        Self::Losange,
        Self::Pentagone,
        Self::Fantome,
        Self::Meduse,
        Self::Poulpe,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cercle => "cercle",
            Self::Galet => "galet",
            Self::Squircle => "squircle",
            Self::Capsule => "capsule",
            Self::Triangle => "triangle",
            Self::Hexagone => "hexagone",
            Self::Nuage => "nuage",
            Self::Goutte => "goutte",
            Self::Carre => "carre",
            Self::Losange => "losange",
            Self::Pentagone => "pentagone",
            Self::Fantome => "fantome",
            Self::Meduse => "meduse",
            Self::Poulpe => "poulpe",
        }
    }

    pub const fn semantic_alias(self) -> &'static str {
        match self {
            Self::Cercle => "daisy",
            Self::Galet => "lemon",
            Self::Squircle => "blossom",
            Self::Capsule => "persimmon",
            Self::Triangle => "peach",
            Self::Hexagone => "apple",
            Self::Nuage => "clover",
            Self::Goutte => "fig",
            Self::Carre => "strawberry",
            Self::Losange => "lotus",
            Self::Pentagone => "tulip",
            Self::Fantome => "pear",
            Self::Meduse => "bellflower",
            Self::Poulpe => "pomegranate",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Cercle => "太阳花",
            Self::Galet => "小柠檬",
            Self::Squircle => "樱花",
            Self::Capsule => "甜柿",
            Self::Triangle => "水蜜桃",
            Self::Hexagone => "苹果",
            Self::Nuage => "四叶花",
            Self::Goutte => "无花果",
            Self::Carre => "小草莓",
            Self::Losange => "莲花",
            Self::Pentagone => "郁金香",
            Self::Fantome => "甜雪梨",
            Self::Meduse => "风铃花",
            Self::Poulpe => "小石榴",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Cercle => "Sunny Daisy",
            Self::Galet => "Sunny Lemon",
            Self::Squircle => "Cherry Blossom",
            Self::Capsule => "Sweet Persimmon",
            Self::Triangle => "Sweet Peach",
            Self::Hexagone => "Crisp Apple",
            Self::Nuage => "Clover Bloom",
            Self::Goutte => "Sweet Fig",
            Self::Carre => "Sweet Berry",
            Self::Losange => "Lotus Bloom",
            Self::Pentagone => "Tulip Bloom",
            Self::Fantome => "Cozy Pear",
            Self::Meduse => "Bellflower",
            Self::Poulpe => "Pomegranate",
        }
    }

    pub const fn to_supported(self) -> Option<BloubShape> {
        match self {
            Self::Cercle => Some(BloubShape::Cercle),
            Self::Galet => Some(BloubShape::Galet),
            Self::Squircle => Some(BloubShape::Squircle),
            Self::Capsule => Some(BloubShape::Capsule),
            Self::Triangle => Some(BloubShape::Triangle),
            Self::Hexagone => Some(BloubShape::Hexagone),
            Self::Nuage => Some(BloubShape::Nuage),
            Self::Goutte => None,
            Self::Carre => Some(BloubShape::Carre),
            Self::Losange => Some(BloubShape::Losange),
            Self::Pentagone => Some(BloubShape::Pentagone),
            Self::Fantome => Some(BloubShape::Fantome),
            Self::Meduse => Some(BloubShape::Meduse),
            Self::Poulpe => Some(BloubShape::Poulpe),
        }
    }
}

/// 13 brand-supported silhouettes (`Exclude<ShapeId, "goutte">`).
/// Wire IDs remain backward-compatible while visual silhouettes & labels use original Flower & Fruit forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BloubShape {
    Cercle,
    Galet,
    Squircle,
    Capsule,
    Triangle,
    Hexagone,
    Nuage,
    Carre,
    Losange,
    Pentagone,
    Fantome,
    Meduse,
    Poulpe,
}

impl BloubShape {
    pub const ALL: [Self; 13] = [
        Self::Cercle,
        Self::Galet,
        Self::Squircle,
        Self::Capsule,
        Self::Triangle,
        Self::Hexagone,
        Self::Nuage,
        Self::Carre,
        Self::Losange,
        Self::Pentagone,
        Self::Fantome,
        Self::Meduse,
        Self::Poulpe,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cercle => "cercle",
            Self::Galet => "galet",
            Self::Squircle => "squircle",
            Self::Capsule => "capsule",
            Self::Triangle => "triangle",
            Self::Hexagone => "hexagone",
            Self::Nuage => "nuage",
            Self::Carre => "carre",
            Self::Losange => "losange",
            Self::Pentagone => "pentagone",
            Self::Fantome => "fantome",
            Self::Meduse => "meduse",
            Self::Poulpe => "poulpe",
        }
    }

    /// Semantic alias for each original Flower & Fruit avatar silhouette.
    pub const fn semantic_alias(self) -> &'static str {
        match self {
            Self::Cercle => "daisy",
            Self::Galet => "lemon",
            Self::Squircle => "blossom",
            Self::Capsule => "persimmon",
            Self::Triangle => "peach",
            Self::Hexagone => "apple",
            Self::Nuage => "clover",
            Self::Carre => "strawberry",
            Self::Losange => "lotus",
            Self::Pentagone => "tulip",
            Self::Fantome => "pear",
            Self::Meduse => "bellflower",
            Self::Poulpe => "pomegranate",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Cercle => "太阳花",
            Self::Galet => "小柠檬",
            Self::Squircle => "樱花",
            Self::Capsule => "甜柿",
            Self::Triangle => "水蜜桃",
            Self::Hexagone => "苹果",
            Self::Nuage => "四叶花",
            Self::Carre => "小草莓",
            Self::Losange => "莲花",
            Self::Pentagone => "郁金香",
            Self::Fantome => "甜雪梨",
            Self::Meduse => "风铃花",
            Self::Poulpe => "小石榴",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Cercle => "Sunny Daisy",
            Self::Galet => "Sunny Lemon",
            Self::Squircle => "Cherry Blossom",
            Self::Capsule => "Sweet Persimmon",
            Self::Triangle => "Sweet Peach",
            Self::Hexagone => "Crisp Apple",
            Self::Nuage => "Clover Bloom",
            Self::Carre => "Sweet Berry",
            Self::Losange => "Lotus Bloom",
            Self::Pentagone => "Tulip Bloom",
            Self::Fantome => "Cozy Pear",
            Self::Meduse => "Bellflower",
            Self::Poulpe => "Pomegranate",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "cercle" | "daisy" | "sunny_daisy" | "sunny-daisy" | "sunflower" | "moon"
            | "moon_halo" | "moon-halo" | "halo" => Some(Self::Cercle),
            "galet" | "lemon" | "sunny_lemon" | "sunny-lemon" | "citrus" | "bodhi"
            | "bodhi_leaf" | "bodhi-leaf" | "leaf" => Some(Self::Galet),
            "squircle" | "blossom" | "cherry_blossom" | "cherry-blossom" | "sakura"
            | "soft_lotus" | "soft-lotus" => Some(Self::Squircle),
            "capsule" | "persimmon" | "sweet_persimmon" | "sweet-persimmon" | "tangerine"
            | "ruyi" | "ruyi_cloud" | "ruyi-cloud" | "auspicious_cloud" => Some(Self::Capsule),
            "triangle" | "peach" | "sweet_peach" | "sweet-peach" | "mani" | "mani_jewel"
            | "mani-jewel" | "jewel" | "pearl" => Some(Self::Triangle),
            "hexagone" | "apple" | "crisp_apple" | "crisp-apple" | "zenhill" | "zen_hill"
            | "zen-hill" | "hill" | "meru" => Some(Self::Hexagone),
            "nuage" | "clover" | "clover_bloom" | "clover-bloom" | "mandarava" => Some(Self::Nuage),
            "carre" | "strawberry" | "sweet_berry" | "sweet-berry" | "berry" | "lamp"
            | "endless_lamp" | "endless-lamp" | "lantern" => Some(Self::Carre),
            "losange" | "lotus" | "lotus_bloom" | "lotus-bloom" | "spark" | "indra_spark"
            | "indra-spark" | "star" => Some(Self::Losange),
            "pentagone" | "tulip" | "tulip_bloom" | "tulip-bloom" | "conch" | "conch_shell"
            | "conch-shell" | "shell" => Some(Self::Pentagone),
            "fantome" | "pear" | "cozy_pear" | "cozy-pear" | "sprout" | "bodhi_sprout"
            | "bodhi-sprout" | "seed" => Some(Self::Fantome),
            "meduse" | "bellflower" | "bell_flower" | "bell-flower" | "canopy" | "cozy_canopy"
            | "cozy-canopy" | "parasol" => Some(Self::Meduse),
            "poulpe" | "pomegranate" | "birdie" | "sweet_birdie" | "sweet-birdie" | "kalavinka"
            | "bird" => Some(Self::Poulpe),
            _ => None,
        }
    }

    pub const fn is_named(self) -> bool {
        matches!(self, Self::Fantome | Self::Meduse | Self::Poulpe)
    }

    pub const fn seeded_lookalike(self) -> Self {
        match self {
            Self::Fantome => Self::Squircle,
            Self::Meduse => Self::Galet,
            Self::Poulpe => Self::Nuage,
            other => other,
        }
    }
}

pub const SUPPORTED_AVATAR_SILHOUETTES: [BloubShape; 13] = BloubShape::ALL;

pub const SEEDED_AVATAR_SILHOUETTES: [EngineShapeId; 11] = [
    EngineShapeId::Cercle,
    EngineShapeId::Galet,
    EngineShapeId::Squircle,
    EngineShapeId::Capsule,
    EngineShapeId::Triangle,
    EngineShapeId::Hexagone,
    EngineShapeId::Nuage,
    EngineShapeId::Goutte,
    EngineShapeId::Carre,
    EngineShapeId::Losange,
    EngineShapeId::Pentagone,
];

pub const SEEDED_SUPPORTED_SILHOUETTES: [BloubShape; 10] = [
    BloubShape::Cercle,
    BloubShape::Galet,
    BloubShape::Squircle,
    BloubShape::Capsule,
    BloubShape::Triangle,
    BloubShape::Hexagone,
    BloubShape::Nuage,
    BloubShape::Carre,
    BloubShape::Losange,
    BloubShape::Pentagone,
];

/// 16 rest expressions (`ExpressionId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BloubExpression {
    Neutre,
    Attentif,
    Surpris,
    Excite,
    Heureux,
    Hilare,
    Colere,
    Triste,
    Effraye,
    Mefiant,
    Confus,
    Curieux,
    Fier,
    Timide,
    Blase,
    Somnolent,
}

impl BloubExpression {
    pub const ALL: [Self; 16] = [
        Self::Neutre,
        Self::Attentif,
        Self::Surpris,
        Self::Excite,
        Self::Heureux,
        Self::Hilare,
        Self::Colere,
        Self::Triste,
        Self::Effraye,
        Self::Mefiant,
        Self::Confus,
        Self::Curieux,
        Self::Fier,
        Self::Timide,
        Self::Blase,
        Self::Somnolent,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Neutre => "neutre",
            Self::Attentif => "attentif",
            Self::Surpris => "surpris",
            Self::Excite => "excite",
            Self::Heureux => "heureux",
            Self::Hilare => "hilare",
            Self::Colere => "colere",
            Self::Triste => "triste",
            Self::Effraye => "effraye",
            Self::Mefiant => "mefiant",
            Self::Confus => "confus",
            Self::Curieux => "curieux",
            Self::Fier => "fier",
            Self::Timide => "timide",
            Self::Blase => "blase",
            Self::Somnolent => "somnolent",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|e| e.as_str() == raw)
    }
}

pub const AVATAR_EXPRESSIONS: [BloubExpression; 16] = BloubExpression::ALL;

/// 15 parametric engine states (`StateId`) with canonical frozen `POSES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BloubParametricState {
    Idle,
    Thinking,
    Wink,
    Wide,
    Alert,
    Notify,
    Exclaim,
    Sleep,
    Egg,
    Hexagon,
    Play,
    Orbit,
    Swirl,
    Burst,
    Comet,
}

impl BloubParametricState {
    pub const ALL: [Self; 15] = [
        Self::Idle,
        Self::Thinking,
        Self::Wink,
        Self::Wide,
        Self::Alert,
        Self::Notify,
        Self::Exclaim,
        Self::Sleep,
        Self::Egg,
        Self::Hexagon,
        Self::Play,
        Self::Orbit,
        Self::Swirl,
        Self::Burst,
        Self::Comet,
    ];

    pub const SEQUENCE: [Self; 14] = [
        Self::Idle,
        Self::Thinking,
        Self::Wink,
        Self::Wide,
        Self::Alert,
        Self::Notify,
        Self::Exclaim,
        Self::Sleep,
        Self::Egg,
        Self::Hexagon,
        Self::Play,
        Self::Orbit,
        Self::Burst,
        Self::Comet,
    ];

    pub const fn canonical_pose_time(self) -> f64 {
        match self {
            Self::Idle => 1.0,
            Self::Thinking => 1.1,
            Self::Wink => 0.8,
            Self::Wide => 0.8,
            Self::Alert => 0.75,
            Self::Notify => 0.9,
            Self::Exclaim => 0.8,
            Self::Sleep => 0.45,
            Self::Egg => 0.8,
            Self::Hexagon => 0.8,
            Self::Play => 0.9,
            Self::Orbit => 1.2,
            Self::Swirl => 0.5,
            Self::Burst => 0.45,
            Self::Comet => 1.15,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShapeSafeStateId {
    Idle,
    Wink,
    Wide,
    Notify,
    Swirl,
}

impl ShapeSafeStateId {
    pub const ALL: [Self; 5] = [
        Self::Idle,
        Self::Wink,
        Self::Wide,
        Self::Notify,
        Self::Swirl,
    ];

    pub const fn to_parametric(self) -> BloubParametricState {
        match self {
            Self::Idle => BloubParametricState::Idle,
            Self::Wink => BloubParametricState::Wink,
            Self::Wide => BloubParametricState::Wide,
            Self::Notify => BloubParametricState::Notify,
            Self::Swirl => BloubParametricState::Swirl,
        }
    }
}

pub const SHAPE_SAFE_STATES: [ShapeSafeStateId; 5] = ShapeSafeStateId::ALL;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlushState {
    Idle,
    Wink,
    Wide,
    Thinking,
    Notify,
    Asleep,
    Failed,
}

impl PlushState {
    pub const ALL: [Self; 7] = [
        Self::Idle,
        Self::Wink,
        Self::Wide,
        Self::Thinking,
        Self::Notify,
        Self::Asleep,
        Self::Failed,
    ];

    pub const fn frozen_pose_time(self) -> f64 {
        match self {
            Self::Wink => BloubParametricState::Wink.canonical_pose_time(),
            Self::Wide => BloubParametricState::Wide.canonical_pose_time(),
            Self::Notify => BloubParametricState::Notify.canonical_pose_time(),
            _ => BloubParametricState::Idle.canonical_pose_time(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlushTransition {
    Flip,
    Pop,
    Warp,
    Dissolve,
    Cut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AvatarMood {
    Idle,
    Working,
    Waiting,
    Failed,
    Responded,
    Connecting,
    Asleep,
}

impl AvatarMood {
    pub const ALL: [Self; 7] = [
        Self::Idle,
        Self::Working,
        Self::Waiting,
        Self::Failed,
        Self::Responded,
        Self::Connecting,
        Self::Asleep,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Waiting => "waiting",
            Self::Failed => "failed",
            Self::Responded => "responded",
            Self::Connecting => "connecting",
            Self::Asleep => "asleep",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|m| m.as_str() == raw)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentStepActivity {
    Searching,
    Browsing,
    Reading,
    Running,
    Editing,
    Delegating,
    Working,
    Reviewing,
}

impl AgentStepActivity {
    pub const ALL: [Self; 8] = [
        Self::Searching,
        Self::Browsing,
        Self::Reading,
        Self::Running,
        Self::Editing,
        Self::Delegating,
        Self::Working,
        Self::Reviewing,
    ];

    pub fn parse(raw: Option<&str>) -> Option<Self> {
        let raw = raw?;
        match raw {
            "searching" => Some(Self::Searching),
            "browsing" => Some(Self::Browsing),
            "reading" => Some(Self::Reading),
            "running" => Some(Self::Running),
            "editing" => Some(Self::Editing),
            "delegating" => Some(Self::Delegating),
            "working" => Some(Self::Working),
            "reviewing" => Some(Self::Reviewing),
            _ => None,
        }
    }
}

/// All 12 `@norbert_bodziony/bloub@0.7.0` palette colors (`ColorId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BloubColorId {
    Encre,
    Brun,
    Rouge,
    Orange,
    Ambre,
    Vert,
    Turquoise,
    Bleu,
    Violet,
    Rose,
    Gris,
    Creme,
}

impl BloubColorId {
    pub const ALL: [Self; 12] = [
        Self::Encre,
        Self::Brun,
        Self::Rouge,
        Self::Orange,
        Self::Ambre,
        Self::Vert,
        Self::Turquoise,
        Self::Bleu,
        Self::Violet,
        Self::Rose,
        Self::Gris,
        Self::Creme,
    ];

    pub const fn hex(self) -> &'static str {
        match self {
            Self::Encre => "#0a0a0c",
            Self::Brun => "#8b5e3c",
            Self::Rouge => "#e8483f",
            Self::Orange => "#f08a24",
            Self::Ambre => "#f0b429",
            Self::Vert => "#3ecf8e",
            Self::Turquoise => "#2fbfa0",
            Self::Bleu => "#3b93f0",
            Self::Violet => "#8b5cf6",
            Self::Rose => "#e152b0",
            Self::Gris => "#a3a3a3",
            Self::Creme => "#f1efe9",
        }
    }
}
