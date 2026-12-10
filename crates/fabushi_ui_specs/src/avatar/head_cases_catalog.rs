//! Pure-Rust 30-character Head Cases avatar catalog for Fabushi (zero GPUI dependency).
//!
//! Covers all 12 Buddhist Sutra figures (`HeadCaseGroup::Sutra`, `sutra:<id>`) and all
//! 18 Fabushi Crew &《山海经》characters (`HeadCaseGroup::Crew`, `headcase:<id>`), plus
//! deterministic mapping from legacy `plush:*`, `PlushCharacterId`, `ShanhaijingBeastId`,
//! `EngineShapeId`, `BloubShape`, and arbitrary bot seeds.

use serde::{Deserialize, Serialize};

use crate::contracts::avatar::{BloubShape, EngineShapeId, stable_index};

use super::plush_renderer::bloub_shape_to_engine;
use super::plush_tint::PlushCharacterId;
use super::shanhaijing::ShanhaijingBeastId;

pub const HEAD_CASE_COUNT: usize = 30;
pub const HEAD_CASE_SUTRA_COUNT: usize = 12;
pub const HEAD_CASE_CREW_COUNT: usize = 18;
pub const HEAD_CASE_ALL24_COUNT: usize = 24;

/// Roster group for each Head Cases avatar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeadCaseGroup {
    Sutra,
    Crew,
}

impl HeadCaseGroup {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sutra => "sutra",
            Self::Crew => "crew",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Sutra => "佛经人物",
            Self::Crew => "工坊山海",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sutra" | "sutra12" => Some(Self::Sutra),
            "crew" | "crew18" => Some(Self::Crew),
            _ => None,
        }
    }
}

/// Editorial nose geometry variant projected in 2.5D spherical space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeadCaseNoseKind {
    None, Small, Button, Round, Bulb, Broad, Sharp, Long, Bark, Cat,
}

impl HeadCaseNoseKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none", Self::Small => "small", Self::Button => "button",
            Self::Round => "round", Self::Bulb => "bulb", Self::Broad => "broad",
            Self::Sharp => "sharp", Self::Long => "long", Self::Bark => "bark",
            Self::Cat => "cat",
        }
    }
}

/// Editorial eyebrow shape & expression tilt style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeadCaseBrowKind {
    None, Gentle, Neat, Wise, Jolly, Fierce, Sly,
    Suspicious, Brooding, Bold, Quirky, Sleepy, Cool,
}

impl HeadCaseBrowKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none", Self::Gentle => "gentle", Self::Neat => "neat",
            Self::Wise => "wise", Self::Jolly => "jolly", Self::Fierce => "fierce",
            Self::Sly => "sly", Self::Suspicious => "suspicious", Self::Brooding => "brooding",
            Self::Bold => "bold", Self::Quirky => "quirky", Self::Sleepy => "sleepy",
            Self::Cool => "cool",
        }
    }
}

/// Canonical identifier for all 30 pure-code 2.5D Head Cases characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeadCaseId {
    // 12 Buddhist Sutra figures (`HeadCaseGroup::Sutra`)
    Shakya, Guanyin, Manjushri, Vimalakirti, Ksitigarbha, Ananda,
    Kasyapa, Sudhana, Bodhidharma, Budai, Weituo, Longnv,
    // 18 Crew & Shanhaijing figures (`HeadCaseGroup::Crew`)
    Astro, Noir, Mecha, Botanist, Kitsune, Ronin,
    Oracle, Diver, Phantom, Aviator, Alchemist, Chef,
    Tiger, Catbot, Turtle, Shaman, Vinyl, Glitch,
}

impl HeadCaseId {
    pub const ALL: [Self; HEAD_CASE_COUNT] = [
        Self::Shakya, Self::Guanyin, Self::Manjushri, Self::Vimalakirti, Self::Ksitigarbha, Self::Ananda,
        Self::Kasyapa, Self::Sudhana, Self::Bodhidharma, Self::Budai, Self::Weituo, Self::Longnv,
        Self::Astro, Self::Noir, Self::Mecha, Self::Botanist, Self::Kitsune, Self::Ronin,
        Self::Oracle, Self::Diver, Self::Phantom, Self::Aviator, Self::Alchemist, Self::Chef,
        Self::Tiger, Self::Catbot, Self::Turtle, Self::Shaman, Self::Vinyl, Self::Glitch,
    ];

    pub const SUTRA_ALL: [Self; HEAD_CASE_SUTRA_COUNT] = [
        Self::Shakya, Self::Guanyin, Self::Manjushri, Self::Vimalakirti, Self::Ksitigarbha, Self::Ananda,
        Self::Kasyapa, Self::Sudhana, Self::Bodhidharma, Self::Budai, Self::Weituo, Self::Longnv,
    ];

    pub const CREW_ALL: [Self; HEAD_CASE_CREW_COUNT] = [
        Self::Astro, Self::Noir, Self::Mecha, Self::Botanist, Self::Kitsune, Self::Ronin,
        Self::Oracle, Self::Diver, Self::Phantom, Self::Aviator, Self::Alchemist, Self::Chef,
        Self::Tiger, Self::Catbot, Self::Turtle, Self::Shaman, Self::Vinyl, Self::Glitch,
    ];

    pub const ALL24: [Self; HEAD_CASE_ALL24_COUNT] = [
        Self::Shakya, Self::Guanyin, Self::Manjushri, Self::Vimalakirti, Self::Ksitigarbha, Self::Ananda,
        Self::Kasyapa, Self::Sudhana, Self::Bodhidharma, Self::Budai, Self::Weituo, Self::Longnv,
        Self::Astro, Self::Noir, Self::Mecha, Self::Botanist, Self::Kitsune, Self::Ronin,
        Self::Oracle, Self::Diver, Self::Aviator, Self::Catbot, Self::Turtle, Self::Glitch,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shakya => "shakya", Self::Guanyin => "guanyin", Self::Manjushri => "manjushri",
            Self::Vimalakirti => "vimalakirti", Self::Ksitigarbha => "ksitigarbha", Self::Ananda => "ananda",
            Self::Kasyapa => "kasyapa", Self::Sudhana => "sudhana", Self::Bodhidharma => "bodhidharma",
            Self::Budai => "budai", Self::Weituo => "weituo", Self::Longnv => "longnv",
            Self::Astro => "astro", Self::Noir => "noir", Self::Mecha => "mecha",
            Self::Botanist => "botanist", Self::Kitsune => "kitsune", Self::Ronin => "ronin",
            Self::Oracle => "oracle", Self::Diver => "diver", Self::Phantom => "phantom",
            Self::Aviator => "aviator", Self::Alchemist => "alchemist", Self::Chef => "chef",
            Self::Tiger => "tiger", Self::Catbot => "catbot", Self::Turtle => "turtle",
            Self::Shaman => "shaman", Self::Vinyl => "vinyl", Self::Glitch => "glitch",
        }
    }

    pub const fn spec(self) -> HeadCaseSpec { HEAD_CASE_SPECS[self.index()] }
    pub const fn group(self) -> HeadCaseGroup { self.spec().group }
    pub const fn is_sutra(self) -> bool { matches!(self.group(), HeadCaseGroup::Sutra) }
    pub const fn is_crew(self) -> bool { matches!(self.group(), HeadCaseGroup::Crew) }
    pub const fn in_all24(self) -> bool { self.spec().in_all24 }
    pub const fn wire_id(self) -> &'static str { self.spec().wire_id }
    pub const fn display_en(self) -> &'static str { self.spec().display_en }
    pub const fn display_zh(self) -> &'static str { self.spec().display_zh }
    pub const fn role_zh(self) -> &'static str { self.spec().role_zh }
    pub const fn power_desc_zh(self) -> &'static str { self.spec().power_desc_zh }

    /// Deterministic autonomous breathing/glance phase matching `idx * 0.77 + 0.3`.
    pub fn default_phase(self) -> f64 {
        (self.index() as f64) * 0.77 + 0.3
    }

    fn parse_sutra_bare(token: &str) -> Option<Self> {
        match token {
            "shakya" | "sakyamuni" | "buddha" => Some(Self::Shakya),
            "guanyin" | "avalokitesvara" => Some(Self::Guanyin),
            "manjushri" | "wenshu" => Some(Self::Manjushri),
            "vimalakirti" | "weimo" => Some(Self::Vimalakirti),
            "ksitigarbha" | "dizang" => Some(Self::Ksitigarbha),
            "ananda" | "anan" => Some(Self::Ananda),
            "kasyapa" | "mahakasyapa" | "jiaye" => Some(Self::Kasyapa),
            "sudhana" | "shancai" => Some(Self::Sudhana),
            "bodhidharma" | "dharma" | "damo" => Some(Self::Bodhidharma),
            "budai" | "maitreya" | "mile" => Some(Self::Budai),
            "weituo" | "skanda" => Some(Self::Weituo),
            "longnv" | "naga_girl" | "naga-girl" | "nagagirl" => Some(Self::Longnv),
            _ => None,
        }
    }

    fn parse_crew_bare(token: &str) -> Option<Self> {
        match token {
            "astro" => Some(Self::Astro),
            "noir" => Some(Self::Noir),
            "mecha" => Some(Self::Mecha),
            "botanist" | "sylvan" => Some(Self::Botanist),
            "kitsune" => Some(Self::Kitsune),
            "ronin" | "azure" => Some(Self::Ronin),
            "oracle" => Some(Self::Oracle),
            "diver" | "nautilus" => Some(Self::Diver),
            "phantom" | "nocturne" => Some(Self::Phantom),
            "aviator" | "phoenix" => Some(Self::Aviator),
            "alchemist" => Some(Self::Alchemist),
            "chef" | "maestro" => Some(Self::Chef),
            "tiger" | "baihu" => Some(Self::Tiger),
            "catbot" | "inkcat" | "cat" => Some(Self::Catbot),
            "turtle" | "xuanwu" => Some(Self::Turtle),
            "shaman" | "fuzhu" => Some(Self::Shaman),
            "vinyl" | "groove" => Some(Self::Vinyl),
            "glitch" | "moke" => Some(Self::Glitch),
            _ => None,
        }
    }

    fn parse_legacy_plush_bare(token: &str) -> Option<Self> {
        match token {
            "nexo" => Some(Self::Ronin),
            "vita" => Some(Self::Botanist),
            "cloe" => Some(Self::Aviator),
            "malu" => Some(Self::Kitsune),
            "yoshi" => Some(Self::Noir),
            "fred" => Some(Self::Astro),
            "squircle" => Some(Self::Tiger),
            "nuage" => Some(Self::Turtle),
            "fantome" => Some(Self::Oracle),
            "poulpe" => Some(Self::Shaman),
            other => BloubShape::parse(other).map(Self::from_bloub_shape),
        }
    }

    /// Parses bare IDs, `sutra:<id>`, `headcase:<id>`, `core:<id>`, or legacy `plush:<slot>`.
    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        if let Some(rest) = lower.strip_prefix("sutra:") {
            return Self::parse_sutra_bare(rest);
        }
        if let Some(rest) = lower.strip_prefix("headcase:") {
            return Self::parse_sutra_bare(rest).or_else(|| Self::parse_crew_bare(rest));
        }
        if let Some(rest) = lower.strip_prefix("core:") {
            return Self::parse_crew_bare(rest);
        }
        if let Some(rest) = lower.strip_prefix("plush:") {
            return Self::parse_legacy_plush_bare(rest);
        }
        Self::parse_sutra_bare(&lower)
            .or_else(|| Self::parse_crew_bare(&lower))
            .or_else(|| Self::parse_legacy_plush_bare(&lower))
    }

    /// Maps all 10《山海经》beasts bijectively onto their canonical Head Cases personas,
    /// commuting identically with `ShanhaijingBeastId::preset_wire_id()` (`plush:*`).
    pub const fn from_shanhaijing(beast: ShanhaijingBeastId) -> Self {
        match beast {
            ShanhaijingBeastId::Dragon => Self::Ronin,
            ShanhaijingBeastId::Phoenix => Self::Aviator,
            ShanhaijingBeastId::Qilin => Self::Botanist,
            ShanhaijingBeastId::Baihu => Self::Tiger,
            ShanhaijingBeastId::Xuanwu => Self::Turtle,
            ShanhaijingBeastId::Baize => Self::Noir,
            ShanhaijingBeastId::Jiuweihu => Self::Kitsune,
            ShanhaijingBeastId::Kunpeng => Self::Astro,
            ShanhaijingBeastId::Qingluan => Self::Oracle,
            ShanhaijingBeastId::Fuzhu => Self::Shaman,
        }
    }

    /// Maps the 6 legacy named `PlushCharacterId` presets onto their canonical Head Cases personas.
    pub const fn from_plush_character(character: PlushCharacterId) -> Self {
        match character {
            PlushCharacterId::Nexo => Self::Ronin,
            PlushCharacterId::Vita => Self::Botanist,
            PlushCharacterId::Cloe => Self::Aviator,
            PlushCharacterId::Malu => Self::Kitsune,
            PlushCharacterId::Yoshi => Self::Noir,
            PlushCharacterId::Fred => Self::Astro,
        }
    }

    /// Maps all 14 `EngineShapeId` silhouettes onto 14 distinct Head Cases characters,
    /// preserving the 4 `OPENBOT_PLUSH_AVATAR_PRESETS` shape slots (`squircle`, `nuage`,
    /// `fantome`, `poulpe`).
    pub const fn from_engine_shape(shape: EngineShapeId) -> Self {
        match shape {
            EngineShapeId::Cercle => Self::Shakya,
            EngineShapeId::Triangle => Self::Guanyin,
            EngineShapeId::Hexagone => Self::Manjushri,
            EngineShapeId::Squircle => Self::Tiger,
            EngineShapeId::Nuage => Self::Turtle,
            EngineShapeId::Capsule => Self::Vimalakirti,
            EngineShapeId::Galet => Self::Kitsune,
            EngineShapeId::Pentagone => Self::Diver,
            EngineShapeId::Losange => Self::Bodhidharma,
            EngineShapeId::Carre => Self::Mecha,
            EngineShapeId::Fantome => Self::Oracle,
            EngineShapeId::Poulpe => Self::Shaman,
            EngineShapeId::Meduse => Self::Longnv,
            EngineShapeId::Goutte => Self::Catbot,
        }
    }

    pub const fn from_bloub_shape(shape: BloubShape) -> Self {
        Self::from_engine_shape(bloub_shape_to_engine(shape))
    }

    pub const fn resolve(character: Option<PlushCharacterId>, shape: EngineShapeId) -> Self {
        match character {
            Some(ch) => Self::from_plush_character(ch),
            None => Self::from_engine_shape(shape),
        }
    }

    /// Resolves any explicit wire token or arbitrary bot/agent seed deterministically
    /// across all 30 Head Cases characters (12 Buddhist Sutra + 18 Crew).
    pub fn from_seed(seed: &str) -> Self {
        if let Some(parsed) = Self::parse(seed) {
            return parsed;
        }
        Self::ALL[stable_index(seed, HEAD_CASE_COUNT)]
    }
}

/// Returns `true` when `raw` is a canonical `sutra:<id>` or `headcase:<id>` wire token.
pub fn is_valid_head_case_wire_token(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("sutra:") {
        return HeadCaseId::parse_sutra_bare(rest).is_some();
    }
    if let Some(rest) = lower.strip_prefix("headcase:") {
        return HeadCaseId::parse_sutra_bare(rest)
            .or_else(|| HeadCaseId::parse_crew_bare(rest))
            .is_some();
    }
    false
}

/// Complete static visual & metadata specification for one Head Cases character.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeadCaseSpec {
    pub id: HeadCaseId,
    pub group: HeadCaseGroup,
    pub wire_id: &'static str,
    pub display_en: &'static str,
    pub display_zh: &'static str,
    pub role_zh: &'static str,
    pub power_desc_zh: &'static str,
    pub skin_rgb: [u8; 3],
    pub hair_rgb: [u8; 3],
    pub suit_rgb: [u8; 3],
    pub suit_accent_rgb: [u8; 3],
    pub head_w: f64,
    pub head_h: f64,
    pub nose_kind: HeadCaseNoseKind,
    pub brow_kind: HeadCaseBrowKind,
    pub in_all24: bool,
}

#[allow(clippy::too_many_arguments)]
const fn spec_entry(
    id: HeadCaseId,
    group: HeadCaseGroup,
    wire_id: &'static str,
    display_en: &'static str,
    display_zh: &'static str,
    role_zh: &'static str,
    power_desc_zh: &'static str,
    skin_rgb: [u8; 3],
    hair_rgb: [u8; 3],
    suit_rgb: [u8; 3],
    suit_accent_rgb: [u8; 3],
    head_w: f64,
    head_h: f64,
    nose_kind: HeadCaseNoseKind,
    brow_kind: HeadCaseBrowKind,
    in_all24: bool,
) -> HeadCaseSpec {
    HeadCaseSpec {
        id, group, wire_id, display_en, display_zh, role_zh, power_desc_zh,
        skin_rgb, hair_rgb, suit_rgb, suit_accent_rgb, head_w, head_h,
        nose_kind, brow_kind, in_all24,
    }
}

/// Canonical 30-character Head Cases specification table (indexed by `HeadCaseId::index`).
pub const HEAD_CASE_SPECS: [HeadCaseSpec; HEAD_CASE_COUNT] = [
    // ======================== 12 BUDDHIST SUTRA FIGURES ========================
    spec_entry(
        HeadCaseId::Shakya, HeadCaseGroup::Sutra, "sutra:shakya", "SHAKYA", "释迦世尊",
        "《金刚经》《法华经》· 般若导师",
        "【拈花微笑】轻拈金莲花枝，背后光轮绽放暖金佛光",
        [0xE7, 0xCF, 0xAF], [0x27, 0x2A, 0x38], [0xC6, 0x6A, 0x36], [0xDF, 0xB1, 0x58],
        0.87, 1.07, HeadCaseNoseKind::Long, HeadCaseBrowKind::Gentle, true,
    ),
    spec_entry(
        HeadCaseId::Guanyin, HeadCaseGroup::Sutra, "sutra:guanyin", "GUANYIN", "白衣观音",
        "《心经》《普门品》· 慈悲应答",
        "【杨枝甘露】轻拂杨柳枝，清露化作莲纹涟漪与 \"闻声救苦\"",
        [0xEF, 0xE2, 0xD4], [0x24, 0x25, 0x2C], [0xE6, 0xE1, 0xD7], [0x5A, 0xA4, 0x96],
        0.83, 1.06, HeadCaseNoseKind::Small, HeadCaseBrowKind::Gentle, true,
    ),
    spec_entry(
        HeadCaseId::Manjushri, HeadCaseGroup::Sutra, "sutra:manjushri", "MANJUSHRI", "五髻文殊",
        "《华严经》· 智慧架构师",
        "【慧剑斩惑】背后智慧剑金弧出鞘 + 青莲浮现 + 黄框 \"般若智慧.\"",
        [0xE5, 0xCC, 0xB2], [0x23, 0x28, 0x36], [0x33, 0x53, 0x78], [0xDB, 0xAF, 0x4E],
        0.85, 1.05, HeadCaseNoseKind::Sharp, HeadCaseBrowKind::Neat, true,
    ),
    spec_entry(
        HeadCaseId::Vimalakirti, HeadCaseGroup::Sutra, "sutra:vimalakirti", "VIMALAKIRTI", "维摩居士",
        "《维摩诘经》· 辩才顾问",
        "【一默如雷 · 天女散花】冷峻 \"……\" 雷鸣寂静 + 花瓣纷飞不着身",
        [0xE3, 0xCB, 0xB2], [0x2B, 0x28, 0x26], [0xD8, 0xD2, 0xC6], [0x5E, 0x6B, 0x73],
        0.84, 1.08, HeadCaseNoseKind::Sharp, HeadCaseBrowKind::Wise, true,
    ),
    spec_entry(
        HeadCaseId::Ksitigarbha, HeadCaseGroup::Sutra, "sutra:ksitigarbha", "KSITIGARBHA", "地藏愿王",
        "《地藏经》· 守护与持久化",
        "【明珠照幽】摩尼宝珠凌空放光 + 背后六环锡杖清响 \"大愿不空\"",
        [0xE2, 0xC7, 0xAB], [0x3B, 0x34, 0x2E], [0xB5, 0x47, 0x36], [0xD9, 0xA7, 0x49],
        0.87, 1.05, HeadCaseNoseKind::Round, HeadCaseBrowKind::Gentle, true,
    ),
    spec_entry(
        HeadCaseId::Ananda, HeadCaseGroup::Sutra, "sutra:ananda", "ANANDA", "多闻阿难",
        "《楞严经》· 记忆与史官",
        "【如是我闻】古卷贝叶经凌空展卷 + 墨迹流转 + 黄框 \"如是我闻.\"",
        [0xE7, 0xCE, 0xB5], [0x38, 0x32, 0x2E], [0xB6, 0x7D, 0x42], [0x7C, 0x4B, 0x2C],
        0.84, 1.04, HeadCaseNoseKind::Small, HeadCaseBrowKind::Neat, true,
    ),
    spec_entry(
        HeadCaseId::Kasyapa, HeadCaseGroup::Sutra, "sutra:kasyapa", "KASYAPA", "头陀迦叶",
        "《法华经》· 极简禅修长老",
        "【破颜微笑】从严肃苦行瞬间绽开会心大笑 + 金莲瓣飘过 \"破颜一笑!\"",
        [0xD6, 0xBC, 0x9F], [0xE3, 0xDE, 0xD4], [0x56, 0x5A, 0x62], [0x8C, 0x7A, 0x64],
        0.85, 1.09, HeadCaseNoseKind::Long, HeadCaseBrowKind::Wise, true,
    ),
    spec_entry(
        HeadCaseId::Sudhana, HeadCaseGroup::Sutra, "sutra:sudhana", "SUDHANA", "善财童子",
        "《华严经》· 好奇心探索者",
        "【五十三参】双髻微晃 + 头顶星途罗盘点亮 + \"请教善知识!\"",
        [0xEC, 0xD2, 0xB9], [0x25, 0x23, 0x25], [0x6A, 0x94, 0x83], [0xC9, 0x4B, 0x3E],
        0.90, 0.98, HeadCaseNoseKind::Button, HeadCaseBrowKind::Jolly, true,
    ),
    spec_entry(
        HeadCaseId::Bodhidharma, HeadCaseGroup::Sutra, "sutra:bodhidharma", "DHARMA", "面壁达摩",
        "禅宗初祖 · 深度专注内核",
        "【一苇渡江】红袍下墨色江浪翻涌 + 翠苇凌波 + 黄框 \"直指人心.\"",
        [0xC9, 0x9F, 0x7C], [0x22, 0x1E, 0x1C], [0xA8, 0x32, 0x2A], [0xD8, 0xA8, 0x46],
        0.93, 1.04, HeadCaseNoseKind::Broad, HeadCaseBrowKind::Fierce, true,
    ),
    spec_entry(
        HeadCaseId::Budai, HeadCaseGroup::Sutra, "sutra:budai", "BUDAI", "布袋弥勒",
        "《弥勒下生经》· 乐观大度伙伴",
        "【布袋乾坤】肩后布袋嘭地绽出祥云、仙桃与金星 + 开怀大笑 \"大肚能容!\"",
        [0xEB, 0xCD, 0xB0], [0x45, 0x3A, 0x32], [0xC9, 0x92, 0x42], [0x7D, 0x4B, 0x28],
        1.01, 0.98, HeadCaseNoseKind::Bulb, HeadCaseBrowKind::Jolly, true,
    ),
    spec_entry(
        HeadCaseId::Weituo, HeadCaseGroup::Sutra, "sutra:weituo", "WEITUO", "护法韦驮",
        "《金光明经》· 安全守卫官",
        "【降魔宝杵】金眸骤亮 + 金刚降魔杵凌空乍现伴白金电弧",
        [0xE3, 0xC8, 0xAD], [0x25, 0x23, 0x24], [0xBA, 0x42, 0x34], [0xDC, 0xB2, 0x52],
        0.87, 1.05, HeadCaseNoseKind::Sharp, HeadCaseBrowKind::Fierce, true,
    ),
    spec_entry(
        HeadCaseId::Longnv, HeadCaseGroup::Sutra, "sutra:longnv", "NAGA GIRL", "献珠龙女",
        "《妙法莲华经》· 顿悟灵感",
        "【龙女献珠】掌间无价摩尼宝珠虹光绽放 + 碧波丝带飞舞 \"刹那成佛!\"",
        [0xF0, 0xE4, 0xD8], [0x25, 0x4C, 0x56], [0x5B, 0x98, 0x96], [0xD8, 0x6A, 0x5A],
        0.84, 1.03, HeadCaseNoseKind::Small, HeadCaseBrowKind::Sly, true,
    ),
    // ======================== 18 FABUSHI CREW & SHANHAIJING ========================
    spec_entry(
        HeadCaseId::Astro, HeadCaseGroup::Crew, "headcase:astro", "ASTRO", "远航宇航员",
        "星际探索 Agent",
        "面罩上翻露出惊呆脸 + 零重力星尘 + \"HOUSTON?\"",
        [0xE4, 0xC9, 0xAE], [0x4A, 0x36, 0x28], [0xDD, 0xD8, 0xCD], [0xC9, 0x5A, 0x3A],
        0.96, 1.02, HeadCaseNoseKind::Round, HeadCaseBrowKind::Neat, true,
    ),
    spec_entry(
        HeadCaseId::Noir, HeadCaseGroup::Crew, "headcase:noir", "NOIR", "墨影侦探",
        "深度检索 Agent",
        "举起复古放大镜放大右眼 + 漫画黄框 \"ELEMENTARY.\"",
        [0xDF, 0xC5, 0xAC], [0x2B, 0x25, 0x21], [0x4D, 0x48, 0x41], [0x8C, 0x7A, 0x62],
        0.84, 1.07, HeadCaseNoseKind::Sharp, HeadCaseBrowKind::Suspicious, true,
    ),
    spec_entry(
        HeadCaseId::Mecha, HeadCaseGroup::Crew, "headcase:mecha", "MECHA", "铁芯机仆",
        "代码工程 Agent",
        "双眼切换激光雷达扫描 + 螺栓迸发火星 + \"01001000!\"",
        [0xAE, 0xB3, 0xAD], [0x5E, 0x66, 0x69], [0x35, 0x48, 0x58], [0x5B, 0xC8, 0xD8],
        0.94, 0.96, HeadCaseNoseKind::None, HeadCaseBrowKind::None, true,
    ),
    spec_entry(
        HeadCaseId::Botanist, HeadCaseGroup::Crew, "headcase:botanist", "SYLVAN", "苍木树灵",
        "知识园丁 Agent",
        "树冠瞬间绽放手绘野花与新芽 + 漂浮花粉",
        [0x8F, 0x70, 0x52], [0x5A, 0x7B, 0x48], [0x6A, 0x56, 0x43], [0x7C, 0xA3, 0x5A],
        0.86, 1.09, HeadCaseNoseKind::Bark, HeadCaseBrowKind::Gentle, true,
    ),
    spec_entry(
        HeadCaseId::Kitsune, HeadCaseGroup::Crew, "headcase:kitsune", "KITSUNE", "青丘狐面",
        "创意灵感 Agent",
        "狐狸面具掀起露出狡黠眨眼 + 三簇青红狐火环绕",
        [0xE6, 0xCC, 0xBA], [0x25, 0x28, 0x37], [0xA6, 0x3A, 0x34], [0xE2, 0xC9, 0xA8],
        0.85, 1.03, HeadCaseNoseKind::Small, HeadCaseBrowKind::Sly, true,
    ),
    spec_entry(
        HeadCaseId::Ronin, HeadCaseGroup::Crew, "headcase:ronin", "AZURE", "青龙剑客",
        "架构主帅 Agent",
        "青金龙瞳骤亮 + 凌厉水墨拔刀斩弧光 + \"...\"",
        [0xE0, 0xC6, 0xAC], [0x20, 0x32, 0x3B], [0x2E, 0x4C, 0x5E], [0xD1, 0xA6, 0x4B],
        0.86, 1.06, HeadCaseNoseKind::Sharp, HeadCaseBrowKind::Fierce, true,
    ),
    spec_entry(
        HeadCaseId::Oracle, HeadCaseGroup::Crew, "headcase:oracle", "ORACLE", "白泽玄术",
        "推理顾问 Agent",
        "青翠八卦曼陀罗法阵旋转浮现 + 天眼微光",
        [0xE2, 0xC8, 0xB0], [0x27, 0x25, 0x29], [0x9E, 0x32, 0x2D], [0xD8, 0xAF, 0x4B],
        0.84, 1.09, HeadCaseNoseKind::Long, HeadCaseBrowKind::Wise, true,
    ),
    spec_entry(
        HeadCaseId::Diver, HeadCaseGroup::Crew, "headcase:diver", "NAUTILUS", "深潜鲲鹏",
        "数据深挖 Agent",
        "声呐水波纹层层扩散 + 一条橘色小鱼游过舷窗",
        [0xB6, 0x81, 0x52], [0x3B, 0x2F, 0x27], [0x3E, 0x57, 0x5B], [0xC7, 0x8A, 0x4A],
        1.00, 1.00, HeadCaseNoseKind::None, HeadCaseBrowKind::None, true,
    ),
    spec_entry(
        HeadCaseId::Phantom, HeadCaseGroup::Crew, "headcase:phantom", "NOCTURNE", "夜枭暗影",
        "安全审计 Agent",
        "冷酷 \"...\" 气泡后瞬间化作一群墨色夜枭飞散再重聚",
        [0xDE, 0xC5, 0xAD], [0x1E, 0x1F, 0x24], [0x28, 0x2B, 0x31], [0x69, 0x6F, 0x78],
        0.88, 1.05, HeadCaseNoseKind::Sharp, HeadCaseBrowKind::Brooding, false,
    ),
    spec_entry(
        HeadCaseId::Aviator, HeadCaseGroup::Crew, "headcase:aviator", "PHOENIX", "赤翼飞客",
        "高速执行 Agent",
        "护目镜啪嗒拉下 + 红围巾疾风狂舞 + 音速残影颤动",
        [0xE5, 0xC6, 0xA8], [0x72, 0x44, 0x2B], [0x6A, 0x47, 0x33], [0xC9, 0x44, 0x36],
        0.86, 1.03, HeadCaseNoseKind::Button, HeadCaseBrowKind::Bold, true,
    ),
    spec_entry(
        HeadCaseId::Alchemist, HeadCaseGroup::Crew, "headcase:alchemist", "ALCHEMIST", "炼金博士",
        "实验原型 Agent",
        "紫绿炼金烟雾轰然升腾 + 炸毛 + 漫画黄框 \"EUREKA!\"",
        [0xE6, 0xCC, 0xB4], [0xA5, 0x4B, 0x2B], [0x54, 0x64, 0x47], [0xC9, 0x9B, 0x44],
        0.85, 1.06, HeadCaseNoseKind::Round, HeadCaseBrowKind::Quirky, false,
    ),
    spec_entry(
        HeadCaseId::Chef, HeadCaseGroup::Crew, "headcase:chef", "MAESTRO", "食神大厨",
        "内容主理 Agent",
        "锅气金焰腾起 + 抛起一颗热气腾腾小笼包 + \"BON APPÉTIT!\"",
        [0xE8, 0xCB, 0xB2], [0x3B, 0x2C, 0x24], [0xEA, 0xE5, 0xDC], [0xBA, 0x3E, 0x34],
        0.92, 1.00, HeadCaseNoseKind::Bulb, HeadCaseBrowKind::Jolly, false,
    ),
    spec_entry(
        HeadCaseId::Tiger, HeadCaseGroup::Crew, "headcase:tiger", "BAIHU", "白虎拳手",
        "压测攻坚 Agent",
        "冰蓝战意双眸 + 漫画冲击线 + 震荡波扩散",
        [0xDF, 0xC4, 0xAA], [0x24, 0x22, 0x20], [0xDD, 0xD8, 0xCD], [0x2C, 0x3D, 0x4F],
        0.93, 1.02, HeadCaseNoseKind::Broad, HeadCaseBrowKind::Fierce, false,
    ),
    spec_entry(
        HeadCaseId::Catbot, HeadCaseGroup::Crew, "headcase:catbot", "INKCAT", "招财墨猫",
        "桌面常驻助手",
        "猫耳直觉感应锯齿电波 + 瞳孔放大闪亮 + 铃铛叮当",
        [0x27, 0x26, 0x28], [0x27, 0x26, 0x28], [0x2E, 0x2D, 0x30], [0xD9, 0xA8, 0x44],
        0.98, 0.91, HeadCaseNoseKind::Cat, HeadCaseBrowKind::None, true,
    ),
    spec_entry(
        HeadCaseId::Turtle, HeadCaseGroup::Crew, "headcase:turtle", "XUANWU", "玄武隐士",
        "持久记忆 Agent",
        "六边形翡翠结界护盾浮现 + 肩头小青蛇吐信呼应",
        [0xD6, 0xBE, 0xA4], [0xDD, 0xD8, 0xCD], [0x4E, 0x62, 0x4D], [0x5A, 0xA5, 0x98],
        0.90, 1.04, HeadCaseNoseKind::Round, HeadCaseBrowKind::Sleepy, true,
    ),
    spec_entry(
        HeadCaseId::Shaman, HeadCaseGroup::Crew, "headcase:shaman", "FUZHU", "灵鹿夫诸",
        "视觉审美 Agent",
        "鹿角星图连线点亮 + 淡青水露与星芒光环",
        [0xEF, 0xE5, 0xDA], [0x2B, 0x30, 0x3A], [0x76, 0x96, 0x91], [0xD6, 0xAF, 0x56],
        0.82, 1.05, HeadCaseNoseKind::Small, HeadCaseBrowKind::Gentle, false,
    ),
    spec_entry(
        HeadCaseId::Vinyl, HeadCaseGroup::Crew, "headcase:vinyl", "GROOVE", "音浪骑师",
        "播客音频 Agent",
        "耳机喷出双侧霓虹声波弧 + 音符跳动 + \"DROP IT!\"",
        [0x9C, 0x6F, 0x50], [0x23, 0x1F, 0x1D], [0xC5, 0x92, 0x38], [0x33, 0x34, 0x3A],
        0.89, 1.03, HeadCaseNoseKind::Broad, HeadCaseBrowKind::Cool, false,
    ),
    spec_entry(
        HeadCaseId::Glitch, HeadCaseGroup::Crew, "headcase:glitch", "MOKE", "游灵墨客",
        "全能彩蛋 Agent",
        "黄框 \"BREAK TIME.\" 弹出 + 端起冒热气手绘咖啡啜饮",
        [0xEC, 0xE6, 0xDC], [0x26, 0x23, 0x22], [0xA6, 0x3A, 0x32], [0x25, 0x23, 0x22],
        0.89, 1.02, HeadCaseNoseKind::None, HeadCaseBrowKind::None, true,
    ),
];
