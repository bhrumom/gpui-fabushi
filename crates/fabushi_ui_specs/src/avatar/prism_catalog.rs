//! Pure-Rust catalog, palette metadata, and wire-token parsing for Fabushi Prism
//! 3D-SDF Rainbow & Jewel Laser Avatars (zero GPUI dependency).

use crate::contracts::avatar::{BloubShape, fnv1a_utf16_32};
use serde::{Deserialize, Serialize};

pub const PRISM_SHAPE_COUNT: usize = 16;
pub const PRISM_COLOR_COUNT: usize = 16;
pub const PRISM_RAINBOW_COUNT: usize = 8;
pub const PRISM_JEWEL_COUNT: usize = 8;
pub const PRISM_SAFE_MARGIN: f32 = 0.10;

/// 16 original 3D-SDF sculpted object silhouettes for Fabushi Prism.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrismShapeId {
    Bell,
    Paperplane,
    Lantern,
    Mushroom,
    Rocket,
    Teacup,
    Teapot,
    Boat,
    Crown,
    Balloon,
    Umbrella,
    Prism,
    Earphone,
    Camera,
    Kite,
    Key,
}

impl PrismShapeId {
    pub const ALL: [Self; PRISM_SHAPE_COUNT] = [
        Self::Bell,
        Self::Paperplane,
        Self::Lantern,
        Self::Mushroom,
        Self::Rocket,
        Self::Teacup,
        Self::Teapot,
        Self::Boat,
        Self::Crown,
        Self::Balloon,
        Self::Umbrella,
        Self::Prism,
        Self::Earphone,
        Self::Camera,
        Self::Kite,
        Self::Key,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bell => "bell",
            Self::Paperplane => "paperplane",
            Self::Lantern => "lantern",
            Self::Mushroom => "mushroom",
            Self::Rocket => "rocket",
            Self::Teacup => "teacup",
            Self::Teapot => "teapot",
            Self::Boat => "boat",
            Self::Crown => "crown",
            Self::Balloon => "balloon",
            Self::Umbrella => "umbrella",
            Self::Prism => "prism",
            Self::Earphone => "earphone",
            Self::Camera => "camera",
            Self::Kite => "kite",
            Self::Key => "key",
        }
    }

    pub const fn wire_id(self) -> &'static str {
        match self {
            Self::Bell => "prism:bell",
            Self::Paperplane => "prism:paperplane",
            Self::Lantern => "prism:lantern",
            Self::Mushroom => "prism:mushroom",
            Self::Rocket => "prism:rocket",
            Self::Teacup => "prism:teacup",
            Self::Teapot => "prism:teapot",
            Self::Boat => "prism:boat",
            Self::Crown => "prism:crown",
            Self::Balloon => "prism:balloon",
            Self::Umbrella => "prism:umbrella",
            Self::Prism => "prism:prism",
            Self::Earphone => "prism:earphone",
            Self::Camera => "prism:camera",
            Self::Kite => "prism:kite",
            Self::Key => "prism:key",
        }
    }

    pub const fn candy_wire_id(self) -> &'static str {
        match self {
            Self::Bell => "candy:bell",
            Self::Paperplane => "candy:paperplane",
            Self::Lantern => "candy:lantern",
            Self::Mushroom => "candy:mushroom",
            Self::Rocket => "candy:rocket",
            Self::Teacup => "candy:teacup",
            Self::Teapot => "candy:teapot",
            Self::Boat => "candy:boat",
            Self::Crown => "candy:crown",
            Self::Balloon => "candy:balloon",
            Self::Umbrella => "candy:umbrella",
            Self::Prism => "candy:prism",
            Self::Earphone => "candy:earphone",
            Self::Camera => "candy:camera",
            Self::Kite => "candy:kite",
            Self::Key => "candy:key",
        }
    }

    pub const fn display_zh(self) -> &'static str {
        match self {
            Self::Bell => "醒神小铃",
            Self::Paperplane => "折纸飞翼",
            Self::Lantern => "浮光灯笼",
            Self::Mushroom => "蘑菇小灯",
            Self::Rocket => "口袋火箭",
            Self::Teacup => "暖心茶杯",
            Self::Teapot => "胖茶壶",
            Self::Boat => "折纸小船",
            Self::Crown => "小皇冠",
            Self::Balloon => "漂浮气球",
            Self::Umbrella => "晴雨小伞",
            Self::Prism => "棱镜晶石",
            Self::Earphone => "耳机团子",
            Self::Camera => "拍立得",
            Self::Kite => "追风风筝",
            Self::Key => "秘钥小偶",
        }
    }

    pub const fn display_en(self) -> &'static str {
        match self {
            Self::Bell => "BELL",
            Self::Paperplane => "PLANE",
            Self::Lantern => "LANTERN",
            Self::Mushroom => "MUSHROOM",
            Self::Rocket => "ROCKET",
            Self::Teacup => "TEACUP",
            Self::Teapot => "TEAPOT",
            Self::Boat => "BOAT",
            Self::Crown => "CROWN",
            Self::Balloon => "BALLOON",
            Self::Umbrella => "UMBRELLA",
            Self::Prism => "PRISM",
            Self::Earphone => "EARPHONE",
            Self::Camera => "CAMERA",
            Self::Kite => "KITE",
            Self::Key => "KEY",
        }
    }

    pub const fn bilingual_label(self) -> &'static str {
        match self {
            Self::Bell => "醒神小铃 · BELL",
            Self::Paperplane => "折纸飞翼 · PLANE",
            Self::Lantern => "浮光灯笼 · LANTERN",
            Self::Mushroom => "蘑菇小灯 · MUSHROOM",
            Self::Rocket => "口袋火箭 · ROCKET",
            Self::Teacup => "暖心茶杯 · TEACUP",
            Self::Teapot => "胖茶壶 · TEAPOT",
            Self::Boat => "折纸小船 · BOAT",
            Self::Crown => "小皇冠 · CROWN",
            Self::Balloon => "漂浮气球 · BALLOON",
            Self::Umbrella => "晴雨小伞 · UMBRELLA",
            Self::Prism => "棱镜晶石 · PRISM",
            Self::Earphone => "耳机团子 · EARPHONE",
            Self::Camera => "拍立得 · CAMERA",
            Self::Kite => "追风风筝 · KITE",
            Self::Key => "秘钥小偶 · KEY",
        }
    }

    pub const fn role_zh(self) -> &'static str {
        match self {
            Self::Bell => "灵动唤醒 · 彩虹宝石默认旗舰",
            Self::Paperplane => "轻盈疾行 · 极速消息传递",
            Self::Lantern => "温润守夜 · 灵感与研究引路",
            Self::Mushroom => "林间微光 · 好奇探索未知",
            Self::Rocket => "星际冲刺 · 硬核工程执行",
            Self::Teacup => "从容对话 · 细腻贴心陪伴",
            Self::Teapot => "慢炖巧思 · 复杂方案沉淀",
            Self::Boat => "顺流远航 · 多任务稳健统筹",
            Self::Crown => "核心调度 · 团队协作中枢",
            Self::Balloon => "轻快漫游 · 创意与头脑风暴",
            Self::Umbrella => "安全护栏 · 全天候权限守护",
            Self::Prism => "多维折射 · 知识图谱解析",
            Self::Earphone => "语音同频 · 实时会议与播客",
            Self::Camera => "视觉捕捉 · 设计与画面审阅",
            Self::Kite => "御风而行 · 敏锐情报检索",
            Self::Key => "密钥管家 · 精准解锁难题",
        }
    }

    /// Curated default Rainbow & Jewel Laser colorway per shape (matching `MOODS.rainbowMix`).
    pub const fn default_color(self) -> PrismColorId {
        match self {
            Self::Bell => PrismColorId::PrismRainbow,
            Self::Paperplane => PrismColorId::NeonEmerald,
            Self::Lantern => PrismColorId::CandyHolo,
            Self::Mushroom => PrismColorId::ShockMagenta,
            Self::Rocket => PrismColorId::UltraViolet,
            Self::Teacup => PrismColorId::SunburstGold,
            Self::Teapot => PrismColorId::SolarTangerine,
            Self::Boat => PrismColorId::ElectricCyan,
            Self::Crown => PrismColorId::SunsetRainbow,
            Self::Balloon => PrismColorId::AuroraUnicorn,
            Self::Umbrella => PrismColorId::ObsidianRainbow,
            Self::Prism => PrismColorId::LaserCd,
            Self::Earphone => PrismColorId::HyperCobalt,
            Self::Camera => PrismColorId::TropicalNeon,
            Self::Kite => PrismColorId::CherryLaser,
            Self::Key => PrismColorId::CyberRainbow,
        }
    }

    /// Parses `"prism:<id>"` (with optional `.expr` suffix) or bare Prism shape names.
    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        let token = lower.strip_prefix("prism:").unwrap_or(lower.as_str());
        let base = token.split('.').next().unwrap_or(token);
        match base {
            "bell" => Some(Self::Bell),
            "paperplane" | "plane" => Some(Self::Paperplane),
            "lantern" => Some(Self::Lantern),
            "mushroom" => Some(Self::Mushroom),
            "rocket" => Some(Self::Rocket),
            "teacup" | "cup" => Some(Self::Teacup),
            "teapot" | "pot" => Some(Self::Teapot),
            "boat" | "ship" => Some(Self::Boat),
            "crown" => Some(Self::Crown),
            "balloon" => Some(Self::Balloon),
            "umbrella" => Some(Self::Umbrella),
            "prism" | "crystal" => Some(Self::Prism),
            "earphone" | "headphone" => Some(Self::Earphone),
            "camera" | "polaroid" => Some(Self::Camera),
            "kite" => Some(Self::Kite),
            "key" => Some(Self::Key),
            _ => None,
        }
    }

    /// Deterministic shape assignment from an arbitrary bot seed / `agent_id`.
    pub fn from_seed(seed: &str) -> Self {
        let h = fnv1a_utf16_32(if seed.trim().is_empty() {
            "fabushi"
        } else {
            seed.trim()
        });
        Self::ALL[(h as usize) % Self::ALL.len()]
    }

    /// Maps legacy geometric/Bloub silhouettes onto distinct playful Prism objects.
    pub const fn from_bloub_shape(shape: BloubShape) -> Self {
        match shape {
            BloubShape::Cercle => Self::Bell,
            BloubShape::Squircle => Self::Camera,
            BloubShape::Galet => Self::Teacup,
            BloubShape::Capsule => Self::Rocket,
            BloubShape::Hexagone => Self::Prism,
            BloubShape::Nuage => Self::Balloon,
            BloubShape::Triangle => Self::Paperplane,
            BloubShape::Losange => Self::Kite,
            BloubShape::Pentagone => Self::Crown,
            BloubShape::Carre => Self::Lantern,
            BloubShape::Fantome => Self::Umbrella,
            BloubShape::Meduse => Self::Mushroom,
            BloubShape::Poulpe => Self::Earphone,
        }
    }
}

/// Validates `"prism"` or `"prism:<shape>"` wire tokens.
pub fn is_valid_prism_wire_token(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "prism" {
        return true;
    }
    lower
        .strip_prefix("prism:")
        .and_then(PrismShapeId::parse)
        .is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrismColorGroup {
    Rainbow,
    Jewel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrismShaderMode {
    Rainbow,
    CdFoil,
    OilSlick,
    Jewel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrismFinish {
    SilkyHolo,
    LiquidPrism,
    MinimalFlat,
}

/// 16 approved Fabushi Prism colorways: 8 Vivid Rainbows / Holo + 8 Hyper-Vivid Jewel Iridescents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrismColorId {
    PrismRainbow,
    CandyHolo,
    LaserCd,
    TropicalNeon,
    ObsidianRainbow,
    AuroraUnicorn,
    SunsetRainbow,
    CyberRainbow,
    HyperCobalt,
    SolarTangerine,
    NeonEmerald,
    ShockMagenta,
    UltraViolet,
    SunburstGold,
    ElectricCyan,
    CherryLaser,
}

impl PrismColorId {
    pub const ALL: [Self; PRISM_COLOR_COUNT] = [
        Self::PrismRainbow,
        Self::CandyHolo,
        Self::LaserCd,
        Self::TropicalNeon,
        Self::ObsidianRainbow,
        Self::AuroraUnicorn,
        Self::SunsetRainbow,
        Self::CyberRainbow,
        Self::HyperCobalt,
        Self::SolarTangerine,
        Self::NeonEmerald,
        Self::ShockMagenta,
        Self::UltraViolet,
        Self::SunburstGold,
        Self::ElectricCyan,
        Self::CherryLaser,
    ];

    pub const RAINBOW_ALL: [Self; PRISM_RAINBOW_COUNT] = [
        Self::PrismRainbow,
        Self::CandyHolo,
        Self::LaserCd,
        Self::TropicalNeon,
        Self::ObsidianRainbow,
        Self::AuroraUnicorn,
        Self::SunsetRainbow,
        Self::CyberRainbow,
    ];

    pub const JEWEL_ALL: [Self; PRISM_JEWEL_COUNT] = [
        Self::HyperCobalt,
        Self::SolarTangerine,
        Self::NeonEmerald,
        Self::ShockMagenta,
        Self::UltraViolet,
        Self::SunburstGold,
        Self::ElectricCyan,
        Self::CherryLaser,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn group(self) -> PrismColorGroup {
        match self {
            Self::PrismRainbow
            | Self::CandyHolo
            | Self::LaserCd
            | Self::TropicalNeon
            | Self::ObsidianRainbow
            | Self::AuroraUnicorn
            | Self::SunsetRainbow
            | Self::CyberRainbow => PrismColorGroup::Rainbow,
            _ => PrismColorGroup::Jewel,
        }
    }

    pub const fn mode(self) -> PrismShaderMode {
        match self {
            Self::LaserCd => PrismShaderMode::CdFoil,
            Self::ObsidianRainbow => PrismShaderMode::OilSlick,
            Self::PrismRainbow
            | Self::CandyHolo
            | Self::TropicalNeon
            | Self::AuroraUnicorn
            | Self::SunsetRainbow
            | Self::CyberRainbow => PrismShaderMode::Rainbow,
            _ => PrismShaderMode::Jewel,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrismRainbow => "prism_rainbow",
            Self::CandyHolo => "candy_holo",
            Self::LaserCd => "laser_cd",
            Self::TropicalNeon => "tropical_neon",
            Self::ObsidianRainbow => "obsidian_rainbow",
            Self::AuroraUnicorn => "aurora_unicorn",
            Self::SunsetRainbow => "sunset_rainbow",
            Self::CyberRainbow => "cyber_rainbow",
            Self::HyperCobalt => "hyper_cobalt",
            Self::SolarTangerine => "solar_tangerine",
            Self::NeonEmerald => "neon_emerald",
            Self::ShockMagenta => "shock_magenta",
            Self::UltraViolet => "ultra_violet",
            Self::SunburstGold => "sunburst_gold",
            Self::ElectricCyan => "electric_cyan",
            Self::CherryLaser => "cherry_laser",
        }
    }

    pub const fn display_zh(self) -> &'static str {
        match self {
            Self::PrismRainbow => "极光全彩虹",
            Self::CandyHolo => "多巴胺糖果虹",
            Self::LaserCd => "炫彩光盘镭射",
            Self::TropicalNeon => "热带流光虹",
            Self::ObsidianRainbow => "黑曜油膜彩虹",
            Self::AuroraUnicorn => "独角兽极光虹",
            Self::SunsetRainbow => "霓虹落日虹",
            Self::CyberRainbow => "电光赛博虹",
            Self::HyperCobalt => "超电钴蓝",
            Self::SolarTangerine => "烈日柑橘",
            Self::NeonEmerald => "电光翡翠",
            Self::ShockMagenta => "炽焰品红",
            Self::UltraViolet => "紫外霓虹",
            Self::SunburstGold => "流金琥珀",
            Self::ElectricCyan => "极光电青",
            Self::CherryLaser => "樱桃绯红",
        }
    }

    pub const fn display_en(self) -> &'static str {
        match self {
            Self::PrismRainbow => "Aurora Rainbow",
            Self::CandyHolo => "Candy Holo",
            Self::LaserCd => "Laser CD",
            Self::TropicalNeon => "Tropical Neon",
            Self::ObsidianRainbow => "Obsidian Oil",
            Self::AuroraUnicorn => "Unicorn Aurora",
            Self::SunsetRainbow => "Sunset Prism",
            Self::CyberRainbow => "Cyber Holo",
            Self::HyperCobalt => "Hyper Cobalt",
            Self::SolarTangerine => "Solar Orange",
            Self::NeonEmerald => "Neon Emerald",
            Self::ShockMagenta => "Shock Magenta",
            Self::UltraViolet => "Ultra Violet",
            Self::SunburstGold => "Sunburst Gold",
            Self::ElectricCyan => "Electric Cyan",
            Self::CherryLaser => "Cherry Laser",
        }
    }

    pub const fn swatch_rgb(self) -> u32 {
        match self {
            Self::PrismRainbow => 0xFF2284,
            Self::CandyHolo => 0xFF3494,
            Self::LaserCd => 0x00F5FF,
            Self::TropicalNeon => 0xFF2C60,
            Self::ObsidianRainbow => 0x161A2C,
            Self::AuroraUnicorn => 0x12F4FF,
            Self::SunsetRainbow => 0xFF680C,
            Self::CyberRainbow => 0x7A44FF,
            Self::HyperCobalt => 0x1848FF,
            Self::SolarTangerine => 0xFF4A0A,
            Self::NeonEmerald => 0x00D088,
            Self::ShockMagenta => 0xFF1274,
            Self::UltraViolet => 0x6C26FF,
            Self::SunburstGold => 0xFF9400,
            Self::ElectricCyan => 0x00AEFF,
            Self::CherryLaser => 0xFF1C44,
        }
    }

    pub const fn swatch_hex(self) -> &'static str {
        match self {
            Self::PrismRainbow => "#ff2284",
            Self::CandyHolo => "#ff3494",
            Self::LaserCd => "#00f5ff",
            Self::TropicalNeon => "#ff2c60",
            Self::ObsidianRainbow => "#161a2c",
            Self::AuroraUnicorn => "#12f4ff",
            Self::SunsetRainbow => "#ff680c",
            Self::CyberRainbow => "#7a44ff",
            Self::HyperCobalt => "#1848ff",
            Self::SolarTangerine => "#ff4a0a",
            Self::NeonEmerald => "#00d088",
            Self::ShockMagenta => "#ff1274",
            Self::UltraViolet => "#6c26ff",
            Self::SunburstGold => "#ff9400",
            Self::ElectricCyan => "#00aeff",
            Self::CherryLaser => "#ff1c44",
        }
    }

    /// Parses canonical Prism colorway IDs (case-insensitive, supports optional `prism:` prefix).
    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        let tok = lower.strip_prefix("prism:").unwrap_or(lower.as_str());
        match tok {
            "prism_rainbow" | "rainbow" => Some(Self::PrismRainbow),
            "candy_holo" => Some(Self::CandyHolo),
            "laser_cd" => Some(Self::LaserCd),
            "tropical_neon" => Some(Self::TropicalNeon),
            "obsidian_rainbow" | "oil_slick" => Some(Self::ObsidianRainbow),
            "aurora_unicorn" => Some(Self::AuroraUnicorn),
            "sunset_rainbow" => Some(Self::SunsetRainbow),
            "cyber_rainbow" => Some(Self::CyberRainbow),
            "hyper_cobalt" => Some(Self::HyperCobalt),
            "solar_tangerine" => Some(Self::SolarTangerine),
            "neon_emerald" => Some(Self::NeonEmerald),
            "shock_magenta" => Some(Self::ShockMagenta),
            "ultra_violet" => Some(Self::UltraViolet),
            "sunburst_gold" => Some(Self::SunburstGold),
            "electric_cyan" => Some(Self::ElectricCyan),
            "cherry_laser" => Some(Self::CherryLaser),
            _ => None,
        }
    }

    /// Resolves any Prism ID, legacy Grok/OpenBot color name, or `#RRGGBB` hex onto one of the
    /// 16 vivid Rainbow/Jewel colorways.
    pub fn from_color_spec(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(exact) = Self::parse(trimmed) {
            return Some(exact);
        }
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "blue" | "azure" | "indigo" => return Some(Self::HyperCobalt),
            "orange" | "peach" | "brown" => return Some(Self::SolarTangerine),
            "green" | "emerald" | "mint" | "lime" => return Some(Self::NeonEmerald),
            "magenta" | "pink" | "rose" => return Some(Self::ShockMagenta),
            "violet" | "purple" | "lavender" => return Some(Self::UltraViolet),
            "yellow" | "gold" | "amber" => return Some(Self::SunburstGold),
            "cyan" | "teal" | "aqua" | "sky" => return Some(Self::ElectricCyan),
            "red" | "coral" | "crimson" => return Some(Self::CherryLaser),
            "black" | "obsidian" => return Some(Self::ObsidianRainbow),
            "gray" | "grey" | "silver" | "white" => return Some(Self::LaserCd),
            _ => {}
        }
        let hex = lower.strip_prefix('#').unwrap_or(lower.as_str());
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let rgb = u32::from_str_radix(hex, 16).ok()?;
            for c in Self::ALL {
                if c.swatch_rgb() == rgb {
                    return Some(c);
                }
            }
            let r = ((rgb >> 16) & 0xFF) as f32 / 255.0;
            let g = ((rgb >> 8) & 0xFF) as f32 / 255.0;
            let b = (rgb & 0xFF) as f32 / 255.0;
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            let delta = max - min;
            if max < 0.24 {
                return Some(Self::ObsidianRainbow);
            }
            if delta < 0.14 {
                return Some(Self::LaserCd);
            }
            let hue = if (max - r).abs() < 1e-5 {
                60.0 * (((g - b) / delta).rem_euclid(6.0))
            } else if (max - g).abs() < 1e-5 {
                60.0 * (((b - r) / delta) + 2.0)
            } else {
                60.0 * (((r - g) / delta) + 4.0)
            };
            return Some(match hue as u32 {
                0..=16 | 346..=360 => Self::CherryLaser,
                17..=40 => Self::SolarTangerine,
                41..=78 => Self::SunburstGold,
                79..=168 => Self::NeonEmerald,
                169..=208 => Self::ElectricCyan,
                209..=248 => Self::HyperCobalt,
                249..=296 => Self::UltraViolet,
                _ => Self::ShockMagenta,
            });
        }
        None
    }

    pub fn from_seed(seed: &str) -> Self {
        let h = fnv1a_utf16_32(if seed.trim().is_empty() {
            "fabushi"
        } else {
            seed.trim()
        });
        Self::ALL[((h as usize).wrapping_mul(7).wrapping_add(3)) % Self::ALL.len()]
    }

    /// Resolves effective color from an optional raw color string, falling back to the shape's
    /// curated vivid Rainbow/Jewel colorway or seed-hashed rainbow.
    pub fn resolve(raw_color: Option<&str>, shape: PrismShapeId, seed: &str) -> Self {
        if let Some(raw) = raw_color
            && let Some(parsed) = Self::from_color_spec(raw)
        {
            return parsed;
        }
        if seed.trim().is_empty() {
            shape.default_color()
        } else {
            let h = fnv1a_utf16_32(seed.trim());
            if h.is_multiple_of(3) {
                shape.default_color()
            } else {
                Self::RAINBOW_ALL[(h as usize) % Self::RAINBOW_ALL.len()]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn prism_catalog_covers_all_16_shapes_and_16_colorways_uniquely() {
        assert_eq!(PrismShapeId::ALL.len(), PRISM_SHAPE_COUNT);
        assert_eq!(PrismColorId::ALL.len(), PRISM_COLOR_COUNT);
        assert_eq!(PrismColorId::RAINBOW_ALL.len(), PRISM_RAINBOW_COUNT);
        assert_eq!(PrismColorId::JEWEL_ALL.len(), PRISM_JEWEL_COUNT);

        let mut seen_wires = HashSet::new();
        for (i, shape) in PrismShapeId::ALL.iter().copied().enumerate() {
            assert_eq!(shape.index(), i);
            assert!(is_valid_prism_wire_token(shape.wire_id()));
            assert_eq!(PrismShapeId::parse(shape.wire_id()), Some(shape));
            assert_eq!(PrismShapeId::parse(shape.as_str()), Some(shape));
            assert!(seen_wires.insert(shape.wire_id()));
        }

        let mut seen_colors = HashSet::new();
        for (i, col) in PrismColorId::ALL.iter().copied().enumerate() {
            assert_eq!(col.index(), i);
            assert_eq!(PrismColorId::parse(col.as_str()), Some(col));
            assert_eq!(PrismColorId::from_color_spec(col.as_str()), Some(col));
            assert_eq!(PrismColorId::from_color_spec(col.swatch_hex()), Some(col));
            assert!(seen_colors.insert(col.as_str()));
        }

        assert_eq!(
            PrismColorId::from_color_spec("blue"),
            Some(PrismColorId::HyperCobalt)
        );
        assert_eq!(
            PrismColorId::from_color_spec("black"),
            Some(PrismColorId::ObsidianRainbow)
        );
        assert_eq!(
            PrismColorId::from_color_spec("#10B981"),
            Some(PrismColorId::NeonEmerald)
        );
        assert!(is_valid_prism_wire_token("prism"));
        assert!(!is_valid_prism_wire_token("prism:../etc"));
    }
}
