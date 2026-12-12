//! Fabushi Candy Vinyl — Pure-Rust Catalog, Glossy Balloon Vinyl Shader & Orb Swatches.
//!
//! 16 creamy macaron & juicy candy glossy vinyl colorways paired with the 16 original
//! Fabushi 3D-SDF sculpted objects (`candy:bell` .. `candy:key`), featuring wrapped pastel
//! diffuse lighting, chromatic shadows (zero gray mud), subsurface rim bounce, optional
//! soap-bubble pearl iridescence, and wet liquid-white balloon specular ribbons.

use image::{Rgba, RgbaImage};
use serde::{Deserialize, Serialize};

use super::prism_catalog::PrismShapeId;
use super::prism_sdf::PrismNormalSprite;
use super::prism_shader::{clamp01, mix_f, smoothstep};
use crate::contracts::avatar::fnv1a_utf16_32;

pub const CANDY_COLOR_COUNT: usize = 16;
pub const CANDY_MACARON_COUNT: usize = 8;
pub const CANDY_JUICY_COUNT: usize = 8;

/// High-level palette family inside Fabushi Candy Vinyl.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandyColorGroup {
    Macaron,
    Juicy,
}

/// Optical surface finish mode for Fabushi Candy Vinyl avatars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandyFinish {
    /// Creamy inflated balloon vinyl with wet liquid-white specular ribbons (default).
    #[default]
    Vinyl,
    /// Creamy candy base with subtle soap-bubble pearlescent Fresnel rim.
    Pearl,
    /// Extra-juicy translucent jelly glaze with deeper center core.
    Jelly,
}

/// 16 curated Candy Vinyl colorways: 8 Creamy Macarons (led by Butter Lemon,
/// Wisteria Lavender, Mint Seafoam & Soap Bubble) + 8 Juicy Candy Glosses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandyColorId {
    // --- 8 Creamy Macaron Vinyl ---
    ButterLemon,
    WisteriaLavender,
    MintSeafoam,
    SakuraMilk,
    SkyCloud,
    PeachCream,
    PistachioMilk,
    SoapBubble,
    // --- 8 Juicy Candy Vinyl ---
    MangoPudding,
    BerryMacaron,
    BlueberrySoda,
    CoralCandy,
    LimeFizz,
    LilacJelly,
    LagoonAqua,
    VanillaPearl,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CandyPaletteSpec {
    pub light: [f32; 3],
    pub mid: [f32; 3],
    pub shadow: [f32; 3],
    pub bounce: [f32; 3],
    pub is_bubble: bool,
}

impl CandyColorId {
    pub const MACARON_ALL: [Self; CANDY_MACARON_COUNT] = [
        Self::ButterLemon,
        Self::WisteriaLavender,
        Self::MintSeafoam,
        Self::SakuraMilk,
        Self::SkyCloud,
        Self::PeachCream,
        Self::PistachioMilk,
        Self::SoapBubble,
    ];

    pub const JUICY_ALL: [Self; CANDY_JUICY_COUNT] = [
        Self::MangoPudding,
        Self::BerryMacaron,
        Self::BlueberrySoda,
        Self::CoralCandy,
        Self::LimeFizz,
        Self::LilacJelly,
        Self::LagoonAqua,
        Self::VanillaPearl,
    ];

    pub const ALL: [Self; CANDY_COLOR_COUNT] = [
        Self::ButterLemon,
        Self::WisteriaLavender,
        Self::MintSeafoam,
        Self::SakuraMilk,
        Self::SkyCloud,
        Self::PeachCream,
        Self::PistachioMilk,
        Self::SoapBubble,
        Self::MangoPudding,
        Self::BerryMacaron,
        Self::BlueberrySoda,
        Self::CoralCandy,
        Self::LimeFizz,
        Self::LilacJelly,
        Self::LagoonAqua,
        Self::VanillaPearl,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn group(self) -> CandyColorGroup {
        match self {
            Self::ButterLemon
            | Self::WisteriaLavender
            | Self::MintSeafoam
            | Self::SakuraMilk
            | Self::SkyCloud
            | Self::PeachCream
            | Self::PistachioMilk
            | Self::SoapBubble => CandyColorGroup::Macaron,
            _ => CandyColorGroup::Juicy,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ButterLemon => "butter_lemon",
            Self::WisteriaLavender => "wisteria_lavender",
            Self::MintSeafoam => "mint_seafoam",
            Self::SakuraMilk => "sakura_milk",
            Self::SkyCloud => "sky_cloud",
            Self::PeachCream => "peach_cream",
            Self::PistachioMilk => "pistachio_milk",
            Self::SoapBubble => "soap_bubble",
            Self::MangoPudding => "mango_pudding",
            Self::BerryMacaron => "berry_macaron",
            Self::BlueberrySoda => "blueberry_soda",
            Self::CoralCandy => "coral_candy",
            Self::LimeFizz => "lime_fizz",
            Self::LilacJelly => "lilac_jelly",
            Self::LagoonAqua => "lagoon_aqua",
            Self::VanillaPearl => "vanilla_pearl",
        }
    }

    pub const fn display_zh(self) -> &'static str {
        match self {
            Self::ButterLemon => "奶油柠檬黄",
            Self::WisteriaLavender => "薰衣草芋泥紫",
            Self::MintSeafoam => "薄荷海盐青",
            Self::SakuraMilk => "樱花草莓奶",
            Self::SkyCloud => "海盐苏打蓝",
            Self::PeachCream => "白桃奶油橘",
            Self::PistachioMilk => "开心果奶绿",
            Self::SoapBubble => "泡泡珍珠白",
            Self::MangoPudding => "芒果布丁橙",
            Self::BerryMacaron => "树莓棉花糖",
            Self::BlueberrySoda => "蓝莓汽水靛",
            Self::CoralCandy => "珊瑚西柚粉",
            Self::LimeFizz => "青柠气泡绿",
            Self::LilacJelly => "丁香葡萄冻",
            Self::LagoonAqua => "晴空碧海蓝",
            Self::VanillaPearl => "香草奶盖金",
        }
    }

    pub const fn display_en(self) -> &'static str {
        match self {
            Self::ButterLemon => "Butter Lemon",
            Self::WisteriaLavender => "Wisteria Lavender",
            Self::MintSeafoam => "Mint Seafoam",
            Self::SakuraMilk => "Sakura Milk",
            Self::SkyCloud => "Sky Cloud",
            Self::PeachCream => "Peach Cream",
            Self::PistachioMilk => "Pistachio Milk",
            Self::SoapBubble => "Soap Bubble",
            Self::MangoPudding => "Mango Pudding",
            Self::BerryMacaron => "Berry Macaron",
            Self::BlueberrySoda => "Blueberry Soda",
            Self::CoralCandy => "Coral Candy",
            Self::LimeFizz => "Lime Fizz",
            Self::LilacJelly => "Lilac Jelly",
            Self::LagoonAqua => "Lagoon Aqua",
            Self::VanillaPearl => "Vanilla Pearl",
        }
    }

    /// Representative solid hex RGB for badges, fallback accents, and serialization.
    pub const fn swatch_rgb(self) -> u32 {
        match self {
            Self::ButterLemon => 0xF6E230,
            Self::WisteriaLavender => 0xB89CF8,
            Self::MintSeafoam => 0x3EEBD4,
            Self::SakuraMilk => 0xFF98C4,
            Self::SkyCloud => 0x64C6FF,
            Self::PeachCream => 0xFFA476,
            Self::PistachioMilk => 0x8EE45C,
            Self::SoapBubble => 0xECF4FF,
            Self::MangoPudding => 0xFFBA2E,
            Self::BerryMacaron => 0xF472D0,
            Self::BlueberrySoda => 0x7A94FF,
            Self::CoralCandy => 0xFF7A78,
            Self::LimeFizz => 0xB6F038,
            Self::LilacJelly => 0xD084FF,
            Self::LagoonAqua => 0x34D6F6,
            Self::VanillaPearl => 0xF8E0A8,
        }
    }

    pub const fn swatch_hex(self) -> &'static str {
        match self {
            Self::ButterLemon => "#F6E230",
            Self::WisteriaLavender => "#B89CF8",
            Self::MintSeafoam => "#3EEBD4",
            Self::SakuraMilk => "#FF98C4",
            Self::SkyCloud => "#64C6FF",
            Self::PeachCream => "#FFA476",
            Self::PistachioMilk => "#8EE45C",
            Self::SoapBubble => "#ECF4FF",
            Self::MangoPudding => "#FFBA2E",
            Self::BerryMacaron => "#F472D0",
            Self::BlueberrySoda => "#7A94FF",
            Self::CoralCandy => "#FF7A78",
            Self::LimeFizz => "#B6F038",
            Self::LilacJelly => "#D084FF",
            Self::LagoonAqua => "#34D6F6",
            Self::VanillaPearl => "#F8E0A8",
        }
    }

    pub(crate) const fn spec(self) -> CandyPaletteSpec {
        match self {
            Self::ButterLemon => CandyPaletteSpec {
                light: [255.0, 251.0, 148.0],
                mid: [246.0, 226.0, 48.0],
                shadow: [198.0, 160.0, 14.0],
                bounce: [255.0, 245.0, 168.0],
                is_bubble: false,
            },
            Self::WisteriaLavender => CandyPaletteSpec {
                light: [232.0, 218.0, 255.0],
                mid: [184.0, 156.0, 248.0],
                shadow: [122.0, 92.0, 204.0],
                bounce: [222.0, 206.0, 255.0],
                is_bubble: false,
            },
            Self::MintSeafoam => CandyPaletteSpec {
                light: [168.0, 255.0, 242.0],
                mid: [62.0, 235.0, 212.0],
                shadow: [16.0, 160.0, 154.0],
                bounce: [152.0, 255.0, 244.0],
                is_bubble: false,
            },
            Self::SakuraMilk => CandyPaletteSpec {
                light: [255.0, 226.0, 239.0],
                mid: [255.0, 152.0, 196.0],
                shadow: [210.0, 80.0, 138.0],
                bounce: [255.0, 214.0, 236.0],
                is_bubble: false,
            },
            Self::SkyCloud => CandyPaletteSpec {
                light: [202.0, 242.0, 255.0],
                mid: [100.0, 198.0, 255.0],
                shadow: [36.0, 124.0, 218.0],
                bounce: [192.0, 238.0, 255.0],
                is_bubble: false,
            },
            Self::PeachCream => CandyPaletteSpec {
                light: [255.0, 232.0, 210.0],
                mid: [255.0, 164.0, 118.0],
                shadow: [218.0, 92.0, 54.0],
                bounce: [255.0, 220.0, 196.0],
                is_bubble: false,
            },
            Self::PistachioMilk => CandyPaletteSpec {
                light: [226.0, 255.0, 190.0],
                mid: [142.0, 228.0, 92.0],
                shadow: [66.0, 164.0, 40.0],
                bounce: [216.0, 255.0, 178.0],
                is_bubble: false,
            },
            Self::SoapBubble => CandyPaletteSpec {
                light: [255.0, 255.0, 255.0],
                mid: [236.0, 244.0, 255.0],
                shadow: [176.0, 194.0, 234.0],
                bounce: [255.0, 218.0, 246.0],
                is_bubble: true,
            },
            Self::MangoPudding => CandyPaletteSpec {
                light: [255.0, 236.0, 146.0],
                mid: [255.0, 186.0, 46.0],
                shadow: [218.0, 114.0, 8.0],
                bounce: [255.0, 226.0, 140.0],
                is_bubble: false,
            },
            Self::BerryMacaron => CandyPaletteSpec {
                light: [255.0, 214.0, 245.0],
                mid: [244.0, 114.0, 208.0],
                shadow: [182.0, 44.0, 152.0],
                bounce: [255.0, 198.0, 242.0],
                is_bubble: false,
            },
            Self::BlueberrySoda => CandyPaletteSpec {
                light: [210.0, 220.0, 255.0],
                mid: [122.0, 148.0, 255.0],
                shadow: [62.0, 84.0, 212.0],
                bounce: [204.0, 216.0, 255.0],
                is_bubble: false,
            },
            Self::CoralCandy => CandyPaletteSpec {
                light: [255.0, 216.0, 210.0],
                mid: [255.0, 122.0, 120.0],
                shadow: [210.0, 56.0, 70.0],
                bounce: [255.0, 206.0, 196.0],
                is_bubble: false,
            },
            Self::LimeFizz => CandyPaletteSpec {
                light: [242.0, 255.0, 162.0],
                mid: [182.0, 240.0, 56.0],
                shadow: [104.0, 178.0, 14.0],
                bounce: [232.0, 255.0, 150.0],
                is_bubble: false,
            },
            Self::LilacJelly => CandyPaletteSpec {
                light: [242.0, 214.0, 255.0],
                mid: [208.0, 132.0, 255.0],
                shadow: [142.0, 60.0, 210.0],
                bounce: [236.0, 202.0, 255.0],
                is_bubble: false,
            },
            Self::LagoonAqua => CandyPaletteSpec {
                light: [184.0, 252.0, 255.0],
                mid: [52.0, 214.0, 246.0],
                shadow: [14.0, 134.0, 196.0],
                bounce: [176.0, 250.0, 255.0],
                is_bubble: false,
            },
            Self::VanillaPearl => CandyPaletteSpec {
                light: [255.0, 251.0, 232.0],
                mid: [248.0, 224.0, 168.0],
                shadow: [198.0, 154.0, 78.0],
                bounce: [255.0, 245.0, 214.0],
                is_bubble: false,
            },
        }
    }

    /// Curated default Candy Vinyl colorway for each of the 16 original shapes
    /// (opening with the reference trio: Butter Lemon, Wisteria Lavender, Mint Seafoam).
    pub const fn default_for_shape(shape: PrismShapeId) -> Self {
        match shape {
            PrismShapeId::Bell => Self::ButterLemon,
            PrismShapeId::Paperplane => Self::SkyCloud,
            PrismShapeId::Lantern => Self::WisteriaLavender,
            PrismShapeId::Mushroom => Self::SakuraMilk,
            PrismShapeId::Rocket => Self::BlueberrySoda,
            PrismShapeId::Teacup => Self::PeachCream,
            PrismShapeId::Teapot => Self::VanillaPearl,
            PrismShapeId::Boat => Self::LagoonAqua,
            PrismShapeId::Crown => Self::MangoPudding,
            PrismShapeId::Balloon => Self::SoapBubble,
            PrismShapeId::Umbrella => Self::LilacJelly,
            PrismShapeId::Prism => Self::MintSeafoam,
            PrismShapeId::Earphone => Self::MintSeafoam,
            PrismShapeId::Camera => Self::CoralCandy,
            PrismShapeId::Kite => Self::PistachioMilk,
            PrismShapeId::Key => Self::LimeFizz,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        let token = lower.strip_prefix("candy:").unwrap_or(lower.as_str());
        match token {
            "butter_lemon" | "butter-lemon" | "lemon" => Some(Self::ButterLemon),
            "wisteria_lavender" | "wisteria-lavender" | "lavender" => Some(Self::WisteriaLavender),
            "mint_seafoam" | "mint-seafoam" | "seafoam" => Some(Self::MintSeafoam),
            "sakura_milk" | "sakura-milk" | "sakura" => Some(Self::SakuraMilk),
            "sky_cloud" | "sky-cloud" => Some(Self::SkyCloud),
            "peach_cream" | "peach-cream" => Some(Self::PeachCream),
            "pistachio_milk" | "pistachio-milk" | "pistachio" => Some(Self::PistachioMilk),
            "soap_bubble" | "soap-bubble" | "bubble" => Some(Self::SoapBubble),
            "mango_pudding" | "mango-pudding" | "mango" => Some(Self::MangoPudding),
            "berry_macaron" | "berry-macaron" | "berry" => Some(Self::BerryMacaron),
            "blueberry_soda" | "blueberry-soda" | "blueberry" => Some(Self::BlueberrySoda),
            "coral_candy" | "coral-candy" => Some(Self::CoralCandy),
            "lime_fizz" | "lime-fizz" => Some(Self::LimeFizz),
            "lilac_jelly" | "lilac-jelly" => Some(Self::LilacJelly),
            "lagoon_aqua" | "lagoon-aqua" => Some(Self::LagoonAqua),
            "vanilla_pearl" | "vanilla-pearl" | "vanilla" => Some(Self::VanillaPearl),
            _ => None,
        }
    }

    /// Maps an arbitrary color spec (Candy ID or `#RRGGBB` hex) to the nearest Candy colorway.
    pub fn from_color_spec(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(exact) = Self::parse(trimmed) {
            return Some(exact);
        }
        let hex = trimmed.trim_start_matches('#');
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let rgb = u32::from_str_radix(hex, 16).ok()?;
            let r = ((rgb >> 16) & 0xFF) as i32;
            let g = ((rgb >> 8) & 0xFF) as i32;
            let b = (rgb & 0xFF) as i32;
            let mut best = Self::ButterLemon;
            let mut best_dist = i32::MAX;
            for cand in Self::ALL {
                let sw = cand.swatch_rgb();
                let dr = r - (((sw >> 16) & 0xFF) as i32);
                let dg = g - (((sw >> 8) & 0xFF) as i32);
                let db = b - ((sw & 0xFF) as i32);
                let d = dr * dr + dg * dg + db * db;
                if d < best_dist {
                    best_dist = d;
                    best = cand;
                }
            }
            return Some(best);
        }
        None
    }

    /// Resolves a Candy colorway from an optional spec, falling back to shape default or seed.
    pub fn resolve(color_spec: Option<&str>, shape: PrismShapeId, seed: &str) -> Self {
        if let Some(spec) = color_spec.filter(|s| !s.trim().is_empty()) {
            if let Some(parsed) = Self::from_color_spec(spec) {
                return parsed;
            }
        }
        if !seed.trim().is_empty() {
            let h = fnv1a_utf16_32(seed.trim());
            if h % 3 == 0 {
                return Self::ALL[(h as usize) % Self::ALL.len()];
            }
        }
        Self::default_for_shape(shape)
    }
}

/// Parses `"candy"` or `"candy:<shape>[.expr]"` into a `PrismShapeId`.
pub fn parse_candy_shape_wire(raw: &str) -> Option<PrismShapeId> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "candy" {
        return Some(PrismShapeId::Bell);
    }
    let rest = lower.strip_prefix("candy:")?;
    let base = rest.split('.').next().unwrap_or(rest);
    if base.is_empty() {
        return Some(PrismShapeId::Bell);
    }
    PrismShapeId::parse(base)
}

/// Returns true iff `raw` is a valid `"candy"` or `"candy:<shape>"` wire token.
pub fn is_valid_candy_wire_token(raw: &str) -> bool {
    parse_candy_shape_wire(raw).is_some()
}

/// Shades a pre-baked `PrismNormalSprite` into a tight `res × res × 4` RGBA buffer
/// using the glossy inflated Candy Balloon / Creamy Macaron Vinyl shader.
pub fn shade_candy_vinyl_buffer(
    sprite: &PrismNormalSprite,
    color: CandyColorId,
    finish: CandyFinish,
    phase_shift: f32,
    tilt_x: f32,
    tilt_y: f32,
) -> Vec<u8> {
    let res = sprite.res as usize;
    let mut out = vec![0u8; res * res * 4];
    let pal = color.spec();
    let is_pearl = finish == CandyFinish::Pearl || pal.is_bubble;
    let is_jelly = finish == CandyFinish::Jelly;

    // Studio top-left-front softbox key light (breathing slightly with cursor tilt)
    let mut lx = -0.34 + tilt_x * 0.16;
    let mut ly = 0.56 - tilt_y * 0.14;
    let mut lz = 0.75_f32;
    let ll = (lx * lx + ly * ly + lz * lz).sqrt().max(1e-5);
    lx /= ll;
    ly /= ll;
    lz /= ll;

    // Primary Blinn-Phong half vector H1 = normalize(L1 + V(0,0,1))
    let mut hx1 = lx;
    let mut hy1 = ly;
    let mut hz1 = lz + 1.0;
    let hl1 = (hx1 * hx1 + hy1 * hy1 + hz1 * hz1).sqrt().max(1e-5);
    hx1 /= hl1;
    hy1 /= hl1;
    hz1 /= hl1;

    // Secondary upper-right glossy rim reflection
    let mut hx2 = 0.44 - tilt_x * 0.10;
    let mut hy2 = 0.42 + tilt_y * 0.08;
    let mut hz2 = 0.79_f32;
    let hl2 = (hx2 * hx2 + hy2 * hy2 + hz2 * hz2).sqrt().max(1e-5);
    hx2 /= hl2;
    hy2 /= hl2;
    hz2 /= hl2;

    for i in 0..sprite.idx.len() {
        let off = sprite.idx[i] as usize;
        let a = sprite.alpha[i];
        let nx = sprite.nx[i];
        let ny = sprite.ny[i];
        let nz = sprite.nz[i];
        let inv_n = 1.0 - nz;

        // 1. Creamy wrapped balloon diffuse (chromatic shadow -> pure mid -> pastel light)
        let ndotl = nx * lx + ny * ly + nz * lz;
        let wrap = if is_jelly {
            clamp01((ndotl + 0.42) / 1.42)
        } else {
            clamp01((ndotl + 0.56) / 1.56)
        };

        let (mut r, mut g, mut b) = if wrap < 0.48 {
            let t = smoothstep(0.0, 0.48, wrap);
            (
                mix_f(pal.shadow[0], pal.mid[0], t),
                mix_f(pal.shadow[1], pal.mid[1], t),
                mix_f(pal.shadow[2], pal.mid[2], t),
            )
        } else {
            let t = smoothstep(0.48, 1.0, wrap) * if is_jelly { 0.78 } else { 0.92 };
            (
                mix_f(pal.mid[0], pal.light[0], t),
                mix_f(pal.mid[1], pal.light[1], t),
                mix_f(pal.mid[2], pal.light[2], t),
            )
        };

        // 2. Subsurface luminous bounce along lower-back curve
        let bounce_mask =
            inv_n.powf(1.75) * smoothstep(-0.35, 0.85, -ny * 0.72 + nx * 0.35);
        let bounce_w = (bounce_mask * if is_jelly { 0.56 } else { 0.38 }).clamp(0.0, 0.58);
        r = mix_f(r, pal.bounce[0], bounce_w);
        g = mix_f(g, pal.bounce[1], bounce_w);
        b = mix_f(b, pal.bounce[2], bounce_w);

        // 3. Delicate soap-bubble pearlescent sheen (for Pearl finish or SoapBubble colorway)
        if is_pearl {
            let f = inv_n.powf(1.45);
            let ang = nx * 1.9 - ny * 1.7 + inv_n * 2.6 + phase_shift * 0.55;
            let pr = 215.0 + 40.0 * (ang * 2.2).sin();
            let pg = 224.0 + 31.0 * (ang * 2.2 + 2.1).sin();
            let pb = 238.0 + 17.0 * (ang * 2.2 + 4.2).sin();
            let pw = if pal.is_bubble {
                (f * 0.74).clamp(0.0, 0.78)
            } else {
                (f * 0.36).clamp(0.0, 0.40)
            };
            r = mix_f(r, pr, pw);
            g = mix_f(g, pg, pw);
            b = mix_f(b, pb, pw);
        }

        // 4. Wet liquid-white balloon specular ribbons (primary + contour-hugging top rim)
        let ndh1 = (nx * hx1 + ny * hy1 + nz * hz1).max(0.0);
        let broad1 = ndh1.powi(if is_jelly { 12 } else { 16 }) * if is_jelly { 0.30 } else { 0.22 };
        let crisp1 = smoothstep(0.87, 0.968, ndh1) * if is_jelly { 0.76 } else { 0.68 };

        let ndh2 = (nx * hx2 + ny * hy2 + nz * hz2).max(0.0);
        let rim_ribbon = smoothstep(0.50, 0.82, inv_n)
            * smoothstep(0.18, 0.92, ny * 0.78 - nx * 0.32)
            * if is_jelly { 0.64 } else { 0.54 };
        let shoulder_glint = smoothstep(0.90, 0.975, ndh2) * 0.42;
        let top_rim =
            inv_n.powf(2.5) * smoothstep(-0.10, 0.88, ny * 0.65 - nx * 0.55) * 0.46;

        let spec_w =
            (broad1 + crisp1 + rim_ribbon * 0.68 + shoulder_glint + top_rim * 0.55).clamp(0.0, 0.92);
        r = mix_f(r, 255.0, spec_w);
        g = mix_f(g, 255.0, spec_w);
        b = mix_f(b, 255.0, spec_w);

        if is_jelly && !pal.is_bubble {
            let core = nz.powf(2.2) * 0.14;
            r = mix_f(r, pal.mid[0], core);
            g = mix_f(g, pal.mid[1], core);
            b = mix_f(b, pal.mid[2], core);
        }

        out[off] = r.round().clamp(0.0, 255.0) as u8;
        out[off + 1] = g.round().clamp(0.0, 255.0) as u8;
        out[off + 2] = b.round().clamp(0.0, 255.0) as u8;
        out[off + 3] = a;
    }

    out
}

/// Renders a crisp circular 3D glossy Candy Vinyl orb swatch (with curved top-left white
/// balloon specular highlight) for desktop color pickers.
pub fn render_candy_swatch_rgba(color: CandyColorId, pixel_size: u32) -> RgbaImage {
    let sz = pixel_size.clamp(12, 128);
    let mut img = RgbaImage::new(sz, sz);
    let pal = color.spec();
    let half = sz as f32 * 0.5;
    let rad = half - 1.0;

    for py in 0..sz {
        let dy = (py as f32 + 0.5 - half) / rad;
        for px in 0..sz {
            let dx = (px as f32 + 0.5 - half) / rad;
            let dist = dx.hypot(dy);
            let alpha = clamp01(0.5 - (dist - 1.0) * rad);
            if alpha <= 0.004 {
                continue;
            }
            let r2 = (dx * dx + dy * dy).min(1.0);
            let nz = (1.0 - r2).sqrt();
            let nx = dx;
            let ny = -dy;
            let inv_n = 1.0 - nz;

            let ndotl = nx * -0.36 + ny * 0.56 + nz * 0.74;
            let wrap = clamp01((ndotl + 0.55) / 1.55);
            let (mut r, mut g, mut b) = if wrap < 0.48 {
                let t = smoothstep(0.0, 0.48, wrap);
                (
                    mix_f(pal.shadow[0], pal.mid[0], t),
                    mix_f(pal.shadow[1], pal.mid[1], t),
                    mix_f(pal.shadow[2], pal.mid[2], t),
                )
            } else {
                let t = smoothstep(0.48, 1.0, wrap) * 0.90;
                (
                    mix_f(pal.mid[0], pal.light[0], t),
                    mix_f(pal.mid[1], pal.light[1], t),
                    mix_f(pal.mid[2], pal.light[2], t),
                )
            };

            if pal.is_bubble {
                let f = inv_n.powf(1.3);
                let ang = nx * 2.2 - ny * 2.0 + inv_n * 2.6;
                let pr = 212.0 + 43.0 * (ang * 2.2).sin();
                let pg = 222.0 + 33.0 * (ang * 2.2 + 2.1).sin();
                let pb = 238.0 + 17.0 * (ang * 2.2 + 4.2).sin();
                let pw = (f * 0.78).clamp(0.0, 0.82);
                r = mix_f(r, pr, pw);
                g = mix_f(g, pg, pw);
                b = mix_f(b, pb, pw);
            }

            // Curved upper-left liquid-white balloon highlight pill
            let hdx = (dx + 0.30) * 0.88 - (dy + 0.34) * 0.47;
            let hdy = (dx + 0.30) * 0.47 + (dy + 0.34) * 0.88;
            let pill = clamp01(1.0 - (hdx / 0.30).hypot(hdy / 0.16));
            let spec = (pill * pill * 0.86 + inv_n.powf(3.0) * 0.25).clamp(0.0, 0.90);
            r = mix_f(r, 255.0, spec);
            g = mix_f(g, 255.0, spec);
            b = mix_f(b, 255.0, spec);

            img.put_pixel(
                px,
                py,
                Rgba([
                    r.round().clamp(0.0, 255.0) as u8,
                    g.round().clamp(0.0, 255.0) as u8,
                    b.round().clamp(0.0, 255.0) as u8,
                    (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }
    img
}
