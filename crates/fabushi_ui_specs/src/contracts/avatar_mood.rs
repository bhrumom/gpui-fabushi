//! Mood presentation, color hues, hover faces, and palette helpers for Fabushi avatars.

use super::avatar_core::*;
use super::avatar_palette::bloub_avatar_profile;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// 8 automatic seed colors (`AUTOMATIC_COLORS` / `ServerPlushColor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerPlushColor {
    Rouge,
    Orange,
    Ambre,
    Vert,
    Turquoise,
    Bleu,
    Violet,
    Rose,
}

impl ServerPlushColor {
    pub const ALL: [Self; 8] = [
        Self::Rouge,
        Self::Orange,
        Self::Ambre,
        Self::Vert,
        Self::Turquoise,
        Self::Bleu,
        Self::Violet,
        Self::Rose,
    ];

    pub const fn hex(self) -> &'static str {
        match self {
            Self::Rouge => "#e8483f",
            Self::Orange => "#f08a24",
            Self::Ambre => "#f0b429",
            Self::Vert => "#3ecf8e",
            Self::Turquoise => "#2fbfa0",
            Self::Bleu => "#3b93f0",
            Self::Violet => "#8b5cf6",
            Self::Rose => "#e152b0",
        }
    }
}

pub const AUTOMATIC_COLORS: [ServerPlushColor; 8] = ServerPlushColor::ALL;

/// Canonical 10 hues (`0 | 30 | 55 | 100 | 150 | 185 | 215 | 245 | 280 | 320`), serialized as JSON integer `u16`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u16)]
pub enum AvatarHue {
    Red = 0,
    Orange = 30,
    Yellow = 55,
    Lime = 100,
    Green = 150,
    Cyan = 185,
    Blue = 215,
    Indigo = 245,
    Violet = 280,
    Magenta = 320,
}

impl AvatarHue {
    pub const ALL: [Self; 10] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Lime,
        Self::Green,
        Self::Cyan,
        Self::Blue,
        Self::Indigo,
        Self::Violet,
        Self::Magenta,
    ];

    pub const fn degrees(self) -> u16 {
        self as u16
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Red => "Red",
            Self::Orange => "Orange",
            Self::Yellow => "Yellow",
            Self::Lime => "Lime",
            Self::Green => "Green",
            Self::Cyan => "Cyan",
            Self::Blue => "Blue",
            Self::Indigo => "Indigo",
            Self::Violet => "Violet",
            Self::Magenta => "Magenta",
        }
    }

    pub const fn swatch(self) -> &'static str {
        match self {
            Self::Red => "#e8483f",
            Self::Orange => "#f08a24",
            Self::Yellow => "#f0b429",
            Self::Lime => "#8ece34",
            Self::Green => "#3ecf8e",
            Self::Cyan => "#2fbfa0",
            Self::Blue => "#3b93f0",
            Self::Indigo => "#5d67ee",
            Self::Violet => "#8b5cf6",
            Self::Magenta => "#e152b0",
        }
    }

    pub const fn from_degrees(value: u16) -> Option<Self> {
        match value {
            0 => Some(Self::Red),
            30 => Some(Self::Orange),
            55 => Some(Self::Yellow),
            100 => Some(Self::Lime),
            150 => Some(Self::Green),
            185 => Some(Self::Cyan),
            215 => Some(Self::Blue),
            245 => Some(Self::Indigo),
            280 => Some(Self::Violet),
            320 => Some(Self::Magenta),
            _ => None,
        }
    }
}

impl TryFrom<u16> for AvatarHue {
    type Error = AvatarContractError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        Self::from_degrees(value).ok_or(AvatarContractError::InvalidHue(value))
    }
}

impl Serialize for AvatarHue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u16(self.degrees())
    }
}

impl<'de> Deserialize<'de> for AvatarHue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = u16::deserialize(deserializer)?;
        Self::from_degrees(raw)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid AvatarHue integer: {raw}")))
    }
}

pub const AVATAR_HUES: [AvatarHue; 10] = AvatarHue::ALL;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AvatarHueChoice {
    pub hue: AvatarHue,
    pub label: &'static str,
}

pub const AVATAR_HUE_CHOICES: [AvatarHueChoice; 10] = [
    AvatarHueChoice {
        hue: AvatarHue::Red,
        label: "Red",
    },
    AvatarHueChoice {
        hue: AvatarHue::Orange,
        label: "Orange",
    },
    AvatarHueChoice {
        hue: AvatarHue::Yellow,
        label: "Yellow",
    },
    AvatarHueChoice {
        hue: AvatarHue::Lime,
        label: "Lime",
    },
    AvatarHueChoice {
        hue: AvatarHue::Green,
        label: "Green",
    },
    AvatarHueChoice {
        hue: AvatarHue::Cyan,
        label: "Cyan",
    },
    AvatarHueChoice {
        hue: AvatarHue::Blue,
        label: "Blue",
    },
    AvatarHueChoice {
        hue: AvatarHue::Indigo,
        label: "Indigo",
    },
    AvatarHueChoice {
        hue: AvatarHue::Violet,
        label: "Violet",
    },
    AvatarHueChoice {
        hue: AvatarHue::Magenta,
        label: "Magenta",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AvatarColorPresetId {
    Pink,
    Sky,
    Navy,
    Wine,
    Brown,
    Sand,
    Grey,
}

impl AvatarColorPresetId {
    pub const ALL: [Self; 7] = [
        Self::Pink,
        Self::Sky,
        Self::Navy,
        Self::Wine,
        Self::Brown,
        Self::Sand,
        Self::Grey,
    ];

    pub const fn hex(self) -> &'static str {
        match self {
            Self::Pink => "#f27ba5",
            Self::Sky => "#38bdf8",
            Self::Navy => "#34479c",
            Self::Wine => "#a8324e",
            Self::Brown => "#8b5e3c",
            Self::Sand => "#d6b98c",
            Self::Grey => "#a3a3a3",
        }
    }

    pub const fn nearest_hue(self) -> Option<AvatarHue> {
        match self {
            Self::Pink => Some(AvatarHue::Magenta),
            Self::Sky => Some(AvatarHue::Cyan),
            Self::Navy => Some(AvatarHue::Blue),
            Self::Wine => Some(AvatarHue::Red),
            Self::Brown => Some(AvatarHue::Orange),
            Self::Sand => Some(AvatarHue::Orange),
            Self::Grey => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum AvatarColorChoice {
    Hue {
        hue: AvatarHue,
        color: Option<&'static str>,
        swatch: &'static str,
    },
    Preset {
        preset: AvatarColorPresetId,
        hue: Option<AvatarHue>,
        color: &'static str,
        swatch: &'static str,
    },
}

pub(crate) const fn hue_choice(hue: AvatarHue) -> AvatarColorChoice {
    AvatarColorChoice::Hue {
        hue,
        color: None,
        swatch: hue.swatch(),
    }
}

pub(crate) const fn preset_choice(preset: AvatarColorPresetId) -> AvatarColorChoice {
    AvatarColorChoice::Preset {
        preset,
        hue: preset.nearest_hue(),
        color: preset.hex(),
        swatch: preset.hex(),
    }
}

pub const AVATAR_COLOR_CHOICES: [AvatarColorChoice; 17] = [
    hue_choice(AvatarHue::Red),
    hue_choice(AvatarHue::Orange),
    hue_choice(AvatarHue::Yellow),
    hue_choice(AvatarHue::Lime),
    hue_choice(AvatarHue::Green),
    hue_choice(AvatarHue::Cyan),
    preset_choice(AvatarColorPresetId::Sky),
    hue_choice(AvatarHue::Blue),
    preset_choice(AvatarColorPresetId::Navy),
    hue_choice(AvatarHue::Indigo),
    hue_choice(AvatarHue::Violet),
    hue_choice(AvatarHue::Magenta),
    preset_choice(AvatarColorPresetId::Pink),
    preset_choice(AvatarColorPresetId::Wine),
    preset_choice(AvatarColorPresetId::Brown),
    preset_choice(AvatarColorPresetId::Sand),
    preset_choice(AvatarColorPresetId::Grey),
];

pub fn is_avatar_color_choice(
    choice: AvatarColorChoice,
    hue: Option<AvatarHue>,
    color: Option<&str>,
) -> bool {
    match choice {
        AvatarColorChoice::Hue { hue: h, .. } => color.is_none() && hue == Some(h),
        AvatarColorChoice::Preset { color: c, .. } => color == Some(c),
    }
}

pub fn is_avatar_seed(value: &str) -> bool {
    let len = value.len();
    (1..=128).contains(&len)
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b':' || b == b'-')
}

pub fn is_avatar_color(value: &str) -> bool {
    value.len() == 7
        && value.as_bytes()[0] == b'#'
        && value.as_bytes()[1..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

const NEUTRAL_SATURATION: f64 = 0.15;

/// Exact IEEE-754 `f64` HSL saturation & hue distance match for `ipc-agent-identity.ts:nearestAvatarHue`.
pub fn nearest_avatar_hue(color: &str) -> Option<AvatarHue> {
    if !is_avatar_color(color) {
        return None;
    }
    let red = f64::from(u8::from_str_radix(&color[1..3], 16).ok()?) / 255.0;
    let green = f64::from(u8::from_str_radix(&color[3..5], 16).ok()?) / 255.0;
    let blue = f64::from(u8::from_str_radix(&color[5..7], 16).ok()?) / 255.0;
    let max = red.max(green).max(blue);
    let min = red.min(green).min(blue);
    let delta = max - min;
    let lightness = (max + min) / 2.0;
    let saturation = if delta == 0.0 {
        0.0
    } else {
        delta / (1.0 - (2.0 * lightness - 1.0).abs())
    };
    if saturation < NEUTRAL_SATURATION {
        return None;
    }
    let sector = if max == red {
        ((green - blue) / delta + 6.0) % 6.0
    } else if max == green {
        (blue - red) / delta + 2.0
    } else {
        (red - green) / delta + 4.0
    };
    let angle = sector * 60.0;
    let mut nearest = AVATAR_HUES[0];
    let mut nearest_distance = f64::INFINITY;
    for hue in AVATAR_HUES {
        let diff = (angle - f64::from(hue.degrees())).abs();
        let distance = diff.min(360.0 - diff);
        if distance < nearest_distance {
            nearest = hue;
            nearest_distance = distance;
        }
    }
    Some(nearest)
}

pub(crate) fn is_flat_seed(seed: &str) -> bool {
    seed.rsplit_once(":flat:")
        .is_some_and(|(_, d)| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

pub fn named_silhouette(seed: &str) -> Option<BloubShape> {
    let (before_num, digits) = seed.rsplit_once(':')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let before_kind = before_num
        .strip_suffix(":face")
        .or_else(|| before_num.strip_suffix(":flat"))?;
    let (_, name) = before_kind.rsplit_once(':')?;
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    match name {
        "fantome" | "pear" | "sprout" => Some(BloubShape::Fantome),
        "meduse" | "bellflower" | "canopy" => Some(BloubShape::Meduse),
        "poulpe" | "pomegranate" | "birdie" => Some(BloubShape::Poulpe),
        _ => None,
    }
}

/// 2-step bucket remap matching `bloub-avatar.ts:seededSilhouette`:
/// hashes `${seed}:shape` modulo 11; iff result is `"goutte"` (index 7),
/// remaps via `SEEDED_SUPPORTED_SILHOUETTES[stableIndex("${seed}:shape:replacement", 10)]`.
pub fn seeded_silhouette(seed: &str) -> BloubShape {
    let idx = stable_index(&format!("{seed}:shape"), SEEDED_AVATAR_SILHOUETTES.len());
    match SEEDED_AVATAR_SILHOUETTES[idx].to_supported() {
        Some(shape) => shape,
        None => {
            let repl = stable_index(
                &format!("{seed}:shape:replacement"),
                SEEDED_SUPPORTED_SILHOUETTES.len(),
            );
            SEEDED_SUPPORTED_SILHOUETTES[repl]
        }
    }
}

pub fn seeded_expression(seed: &str) -> BloubExpression {
    AVATAR_EXPRESSIONS[stable_index(&format!("{seed}:expression"), AVATAR_EXPRESSIONS.len())]
}

pub fn automatic_color(seed: &str) -> ServerPlushColor {
    AUTOMATIC_COLORS[stable_index(&format!("{seed}:color"), AUTOMATIC_COLORS.len())]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BloubAvatarProfile {
    pub shape: BloubShape,
    pub color: String,
    pub expression: BloubExpression,
}

impl BloubAvatarProfile {
    pub fn resolve(seed: &str, hue: Option<AvatarHue>, color: Option<&str>) -> Self {
        bloub_avatar_profile(seed, hue, color)
    }
}
