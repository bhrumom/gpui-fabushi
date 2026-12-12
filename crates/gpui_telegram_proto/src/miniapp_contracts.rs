//! 1:1 Telegram Mini App, BotFather & AI Companion Bot Contracts.
//!
//! Bridges `fabushi_messaging_core::miniapp` permissions/domain concepts with
//! Telegram-compatible BotFather, Mini App UI schema, `initData` HMAC,
//! CloudStorage quota enforcement, and companion AI bot workflows.

use crate::message::InlineKeyboardButton;
pub use fabushi_messaging_core::miniapp::MiniAppPermission;
use serde::{Deserialize, Serialize};

/// Reserved official `@BotFather` user ID (`UserId(777_001)`).
pub const BOTFATHER_USER_ID: i64 = 777_001;
/// Canonical `@BotFather` username.
pub const BOTFATHER_USERNAME: &str = "BotFather";

/// Canonical Fabushi geometric avatar shapes (`profile.json` -> `avatarShape`).
pub const FABUSHI_AVATAR_SHAPES: [&str; 8] = [
    "squircle", "blob", "pebble", "tablet", "hex", "cloud", "teardrop", "wedge",
];

/// Canonical Fabushi avatar accent palette (`profile.json` -> `avatarColor`).
pub const FABUSHI_AVATAR_COLORS: [&str; 8] = [
    "#4F46E5", "#0EA5E9", "#10B981", "#F59E0B", "#EC4899", "#8B5CF6", "#14B8A6", "#F97316",
];

fn stable_seed_hash(seed: &str) -> usize {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in seed.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash as usize
}

/// Deterministic Fabushi avatar shape from an arbitrary seed (e.g. `agent_id` or `@username`).
pub fn default_fabushi_avatar_shape(seed: &str) -> &'static str {
    let idx = stable_seed_hash(seed) % FABUSHI_AVATAR_SHAPES.len();
    FABUSHI_AVATAR_SHAPES[idx]
}

/// Deterministic Fabushi avatar hex color from an arbitrary seed.
pub fn default_fabushi_avatar_color(seed: &str) -> &'static str {
    let idx = (stable_seed_hash(seed) / FABUSHI_AVATAR_SHAPES.len()) % FABUSHI_AVATAR_COLORS.len();
    FABUSHI_AVATAR_COLORS[idx]
}

/// Canonical Grok Bot 0.18 dynamic avatar shapes (`character.tsx` / `scene.ts`).
pub const GROK_AVATAR_SHAPES: [&str; 8] = [
    "blob", "pebble", "squircle", "tablet", "wedge", "hex", "cloud", "teardrop",
];

/// Canonical Grok Bot 0.18 avatar color IDs (11 palette colors including `black`).
pub const GROK_AVATAR_COLOR_IDS: [&str; 11] = [
    "black", "brown", "red", "orange", "yellow", "green", "cyan", "blue", "violet", "magenta",
    "gray",
];

/// Canonical Fabushi Prism 3D-SDF avatar wire shapes (16 original sculpted objects).
pub const PRISM_AVATAR_SHAPES: [&str; 16] = [
    "prism:bell",
    "prism:paperplane",
    "prism:lantern",
    "prism:mushroom",
    "prism:rocket",
    "prism:teacup",
    "prism:teapot",
    "prism:boat",
    "prism:crown",
    "prism:balloon",
    "prism:umbrella",
    "prism:prism",
    "prism:earphone",
    "prism:camera",
    "prism:kite",
    "prism:key",
];

/// Canonical Fabushi Prism Rainbow & Jewel Laser colorway IDs (8 Vivid Rainbows + 8 Hyper Jewels).
pub const PRISM_AVATAR_COLOR_IDS: [&str; 16] = [
    "prism_rainbow",
    "candy_holo",
    "laser_cd",
    "tropical_neon",
    "obsidian_rainbow",
    "aurora_unicorn",
    "sunset_rainbow",
    "cyber_rainbow",
    "hyper_cobalt",
    "solar_tangerine",
    "neon_emerald",
    "shock_magenta",
    "ultra_violet",
    "sunburst_gold",
    "electric_cyan",
    "cherry_laser",
];

/// Canonical Fabushi Candy Vinyl 3D-SDF avatar wire shapes (16 original sculpted objects).
pub const CANDY_AVATAR_SHAPES: [&str; 16] = [
    "candy:bell",
    "candy:paperplane",
    "candy:lantern",
    "candy:mushroom",
    "candy:rocket",
    "candy:teacup",
    "candy:teapot",
    "candy:boat",
    "candy:crown",
    "candy:balloon",
    "candy:umbrella",
    "candy:prism",
    "candy:earphone",
    "candy:camera",
    "candy:kite",
    "candy:key",
];

/// Canonical Fabushi Candy Vinyl colorway IDs (8 Creamy Macarons + 8 Juicy Candy Glosses).
pub const CANDY_AVATAR_COLOR_IDS: [&str; 16] = [
    "butter_lemon",
    "wisteria_lavender",
    "mint_seafoam",
    "sakura_milk",
    "sky_cloud",
    "peach_cream",
    "pistachio_milk",
    "soap_bubble",
    "mango_pudding",
    "berry_macaron",
    "blueberry_soda",
    "coral_candy",
    "lime_fizz",
    "lilac_jelly",
    "lagoon_aqua",
    "vanilla_pearl",
];

/// Grok Bot 0.18 deterministic fallback color IDs (10 non-black palette colors).
pub const GROK_AVATAR_FALLBACK_COLOR_IDS: [&str; 10] = [
    "brown", "red", "orange", "yellow", "green", "cyan", "blue", "violet", "magenta", "gray",
];

/// Sentinel shape value opting out of Grok dynamic avatars in favor of classic circular initials.
pub const CLASSIC_INITIALS_AVATAR_SHAPE: &str = "classic";

/// Grok Bot 0.18 FNV-1a 32-bit hash over UTF-16 code units (exact JS `charCodeAt` parity).
pub fn grok_shipped_hash(value: &str) -> u32 {
    let mut hash: u32 = 2_166_136_261;
    for cu in value.encode_utf16() {
        hash = (hash ^ u32::from(cu)).wrapping_mul(16_777_619);
    }
    hash
}

/// Deterministic Grok Bot 0.18 fallback color index (`0..=9`) into `GROK_AVATAR_FALLBACK_COLOR_IDS`.
pub fn grok_shipped_color_index(value: &str) -> usize {
    let seed = grok_shipped_hash(value) ^ 2_654_435_769;
    let s2 = (seed ^ 2_654_435_769).wrapping_add(1_831_565_813);
    let mut next = (s2 ^ (s2 >> 15)).wrapping_mul(1 | s2);
    next ^= next.wrapping_add((next ^ (next >> 7)).wrapping_mul(61 | next));
    let r = f64::from(next ^ (next >> 14)) / 4_294_967_296.0;
    ((r * 10.0).floor() as usize).min(9)
}

/// Deterministic Grok Bot 0.18 avalanche shape hash for indexing `GROK_AVATAR_SHAPES`.
pub fn grok_shipped_shape_hash(value: &str) -> u32 {
    let mut hash = grok_shipped_hash(value);
    hash = (hash ^ (hash >> 16)).wrapping_mul(73_244_475);
    hash = (hash ^ (hash >> 13)).wrapping_mul(3_266_489_909);
    hash ^ (hash >> 16)
}

/// Resolves an optional persona avatar color into a Fabushi Prism colorway ID, Candy Vinyl
/// colorway ID, Grok color ID, or uppercase `#RRGGBB` hex, falling back deterministically via
/// `grok_shipped_color_index(agent_id)`.
pub fn resolve_grok_persona_color(agent_id: &str, color: Option<&str>) -> String {
    if let Some(raw) = color {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let lower = trimmed.to_ascii_lowercase();
            if PRISM_AVATAR_COLOR_IDS.contains(&lower.as_str())
                || CANDY_AVATAR_COLOR_IDS.contains(&lower.as_str())
                || GROK_AVATAR_COLOR_IDS.contains(&lower.as_str())
            {
                return lower;
            }
            if trimmed.len() == 7
                && trimmed.starts_with('#')
                && trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit())
            {
                return trimmed.to_ascii_uppercase();
            }
            if trimmed.len() == 4
                && trimmed.starts_with('#')
                && trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit())
            {
                let bytes = trimmed.as_bytes();
                let r = (bytes[1] as char).to_ascii_uppercase();
                let g = (bytes[2] as char).to_ascii_uppercase();
                let b = (bytes[3] as char).to_ascii_uppercase();
                return format!("#{r}{r}{g}{g}{b}{b}");
            }
        }
    }
    GROK_AVATAR_FALLBACK_COLOR_IDS[grok_shipped_color_index(agent_id)].to_string()
}

/// Returns `true` when `normalized` (already trimmed & lowercased) is a safe Fabushi Prism
/// (`prism`, `prism:<id>`), Candy Vinyl (`candy`, `candy:<id>`), Plush (`plush`, `plush:<id>`),
/// Bloub (`bloub`, `bloub:<id>`), Buddhist Sutra Head Case (`sutra`, `sutra:<id>`), or Fabushi
/// Crew Head Case (`headcase`, `headcase:<id>`) avatar spec.
pub fn is_valid_openbot_avatar_shape(normalized: &str) -> bool {
    if matches!(
        normalized,
        "prism" | "candy" | "plush" | "bloub" | "sutra" | "headcase"
    ) {
        return true;
    }
    let Some(rest) = normalized
        .strip_prefix("prism:")
        .or_else(|| normalized.strip_prefix("candy:"))
        .or_else(|| normalized.strip_prefix("plush:"))
        .or_else(|| normalized.strip_prefix("bloub:"))
        .or_else(|| normalized.strip_prefix("sutra:"))
        .or_else(|| normalized.strip_prefix("headcase:"))
    else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 48
        && !rest.contains("..")
        && rest.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

/// Resolves an optional persona avatar shape into a Grok dynamic shape ID, an OpenBot/Fabushi
/// `plush:*` / `bloub:*` / `sutra:*` / `headcase:*` avatar spec, or `"classic"`, mapping legacy
/// aliases and falling back deterministically via `grok_shipped_shape_hash(agent_id)`.
pub fn resolve_grok_persona_shape(agent_id: &str, shape: Option<&str>) -> String {
    if let Some(raw) = shape {
        let normalized = raw.trim().to_ascii_lowercase();
        if normalized == CLASSIC_INITIALS_AVATAR_SHAPE {
            return CLASSIC_INITIALS_AVATAR_SHAPE.to_string();
        }
        if is_valid_openbot_avatar_shape(&normalized) {
            return normalized;
        }
        let mapped = match normalized.as_str() {
            "circle" | "round" => "blob",
            "rounded" | "square" | "box" => "squircle",
            "hexagon" => "hex",
            "shield" | "diamond" | "spark" => "wedge",
            other => other,
        };
        if GROK_AVATAR_SHAPES.contains(&mapped) {
            return mapped.to_string();
        }
    }
    GROK_AVATAR_SHAPES[(grok_shipped_shape_hash(agent_id) as usize) % GROK_AVATAR_SHAPES.len()]
        .to_string()
}

/// Normalizes an optional avatar shape against the unified Fabushi/OpenBot/Grok shape catalog.
pub fn normalize_fabushi_avatar_shape(raw: &str, seed: &str) -> String {
    let trimmed = raw.trim();
    let opt = (!trimmed.is_empty()).then_some(trimmed);
    resolve_grok_persona_shape(seed, opt)
}

/// Normalizes an optional avatar color string (Grok color ID or `#RRGGBB` / `#RGB`) with deterministic fallback.
pub fn normalize_fabushi_avatar_color(raw: &str, seed: &str) -> String {
    let trimmed = raw.trim();
    let opt = (!trimmed.is_empty()).then_some(trimmed);
    resolve_grok_persona_color(seed, opt)
}

/// Derives a safe Mahayana/Fabushi `agent_id` slug (`[a-z0-9][a-z0-9._-]*`).
pub fn derive_safe_agent_id(preferred: Option<&str>, username: &str, bot_user_id: i64) -> String {
    let sanitize = |raw: &str| -> String {
        let trimmed = raw.trim().trim_start_matches('@').to_ascii_lowercase();
        let mut out = String::with_capacity(trimmed.len().min(48));
        let mut prev_sep = false;
        for ch in trimmed.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch);
                prev_sep = false;
            } else if matches!(ch, '_' | '-' | '.') && !out.is_empty() && !prev_sep {
                out.push(if ch == '.' { '.' } else { '-' });
                prev_sep = true;
            }
            if out.len() >= 48 {
                break;
            }
        }
        while out.ends_with('-') || out.ends_with('.') || out.ends_with('_') {
            out.pop();
        }
        out
    };

    if let Some(pref) = preferred {
        let clean = sanitize(pref);
        if !clean.is_empty() && clean != "." && clean != ".." {
            return clean;
        }
    }
    let from_user = sanitize(username);
    if !from_user.is_empty() && from_user != "." && from_user != ".." {
        return from_user;
    }
    format!("fabushi-agent-{}", bot_user_id.max(0))
}

/// Telegram Mini App CloudStorage limits (1:1 parity).
pub const CLOUD_STORAGE_MAX_KEYS: usize = 1024;
pub const CLOUD_STORAGE_MAX_KEY_BYTES: usize = 128;
pub const CLOUD_STORAGE_MAX_VALUE_BYTES: usize = 4096;
pub const CLOUD_STORAGE_MAX_TOTAL_BYTES: usize = 5 * 1024 * 1024;

/// Telegram Desktop `Data::BotApp` prolong & refresh intervals.
pub const MINIAPP_PROLONG_TIMEOUT_SECS: u64 = 60;
pub const MINIAPP_REFRESH_BOTS_TIMEOUT_SECS: u64 = 3600;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct BotCommandSpec {
    pub command: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BotRegistryEntry {
    pub bot_user_id: i64,
    pub owner_user_id: i64,
    pub username: String,
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub ai_persona: String,
    #[serde(default)]
    pub menu_button_text: String,
    #[serde(default)]
    pub menu_button_url: String,
    #[serde(default)]
    pub is_official: bool,
    #[serde(default)]
    pub is_inline: bool,
    #[serde(default)]
    pub allow_attach_menu: bool,
    #[serde(default)]
    pub attach_peer_types: Vec<String>,
    #[serde(default)]
    pub commands: Vec<BotCommandSpec>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub avatar_shape: String,
    #[serde(default)]
    pub avatar_color: String,
    #[serde(default)]
    pub preferred_model: String,
    #[serde(default)]
    pub thinking_level: String,
    #[serde(default)]
    pub approval_mode: String,
    #[serde(default)]
    pub toolset_preset: String,
    #[serde(default)]
    pub is_fabushi_bot: bool,
    #[serde(default)]
    pub menu_button_type: String,
    #[serde(default)]
    pub has_main_app: bool,
    #[serde(default)]
    pub main_app_short_name: String,
    #[serde(default)]
    pub privacy_policy_url: String,
    #[serde(default)]
    pub has_settings: bool,
    #[serde(default)]
    pub can_join_groups: bool,
    #[serde(default)]
    pub mau_count: i64,
    #[serde(default)]
    pub allows_write_to_pm: bool,
    #[serde(default)]
    pub app_tos_accepted: bool,
    #[serde(default)]
    pub is_blocked_by_viewer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_agent: Option<crate::coding_agent_contracts::CodingAgentBotConfig>,
}

/// Returned ONLY to the bot owner upon bot creation or token fetch/revocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BotTokenResponse {
    pub bot: BotRegistryEntry,
    pub bot_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_chat_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppThemeParams {
    pub bg_color: String,
    pub secondary_bg_color: String,
    pub text_color: String,
    pub hint_color: String,
    pub button_color: String,
    pub button_text_color: String,
}

impl Default for MiniAppThemeParams {
    fn default() -> Self {
        Self {
            bg_color: "#ffffff".to_string(),
            secondary_bg_color: "#f4f5f7".to_string(),
            text_color: "#111827".to_string(),
            hint_color: "#6b7280".to_string(),
            button_color: "#2481cc".to_string(),
            button_text_color: "#ffffff".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppActionButton {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_color: Option<String>,
    #[serde(default = "default_true")]
    pub is_visible: bool,
    #[serde(default = "default_true")]
    pub is_active: bool,
    #[serde(default)]
    pub is_progress_visible: bool,
    #[serde(default)]
    pub action_id: String,
    #[serde(default)]
    pub sends_data: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum MiniAppWidgetType {
    #[serde(alias = "header")]
    Header,
    #[serde(alias = "badge")]
    Badge,
    #[serde(alias = "metric_card", alias = "metricCard")]
    MetricCard,
    #[default]
    #[serde(alias = "text")]
    Text,
    #[serde(alias = "text_input", alias = "textInput")]
    TextInput,
    #[serde(alias = "select")]
    Select,
    #[serde(alias = "toggle")]
    Toggle,
    #[serde(alias = "counter")]
    Counter,
    #[serde(alias = "list_item", alias = "listItem")]
    ListItem,
    #[serde(alias = "button")]
    Button,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MiniAppUiWidget {
    pub id: String,
    #[serde(alias = "type", alias = "widget_type")]
    pub kind: MiniAppWidgetType,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default)]
    pub checked: bool,
    #[serde(default)]
    pub count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MiniAppUiSchema {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub theme: MiniAppThemeParams,
    #[serde(default)]
    pub widgets: Vec<MiniAppUiWidget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_button: Option<MiniAppActionButton>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_button: Option<MiniAppActionButton>,
    #[serde(default)]
    pub back_button_visible: bool,
    #[serde(default)]
    pub settings_button_visible: bool,
    #[serde(default)]
    pub copilot_suggestions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MiniAppManifestDto {
    pub app_id: String,
    pub bot_username: String,
    pub short_name: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub icon_emoji: String,
    #[serde(default)]
    pub web_url: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub peer_types: Vec<String>,
    #[serde(default)]
    pub requested_permissions: Vec<MiniAppPermission>,
    #[serde(default)]
    pub ui_schema: MiniAppUiSchema,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MiniAppActionSpec {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub output_schema: serde_json::Value,
    pub risk_level: String,
    pub requires_approval: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AgentManifest {
    pub app_id: String,
    pub version: String,
    pub readable_state_schema: serde_json::Value,
    pub actions: Vec<MiniAppActionSpec>,
}

fn is_valid_json_schema_type_name(s: &str) -> bool {
    matches!(
        s,
        "object" | "array" | "string" | "number" | "integer" | "boolean" | "null"
    )
}

fn validate_schema_definition(schema: &serde_json::Value, label: &str) -> Result<(), String> {
    let obj = schema
        .as_object()
        .ok_or_else(|| format!("{label} must be a JSON Schema object"))?;
    if let Some(ty) = obj.get("type") {
        match ty {
            serde_json::Value::String(s) => {
                if !is_valid_json_schema_type_name(s) {
                    return Err(format!("{label} has invalid schema type '{s}'"));
                }
            }
            serde_json::Value::Array(arr) if !arr.is_empty() => {
                for item in arr {
                    let s = item
                        .as_str()
                        .ok_or_else(|| format!("{label}.type array elements must be strings"))?;
                    if !is_valid_json_schema_type_name(s) {
                        return Err(format!("{label} has invalid schema type '{s}'"));
                    }
                }
            }
            _ => {
                return Err(format!(
                    "{label}.type must be a valid JSON Schema type string or array"
                ));
            }
        }
    }
    if let Some(req) = obj.get("required") {
        let arr = req
            .as_array()
            .ok_or_else(|| format!("{label}.required must be an array of field names"))?;
        for item in arr {
            if item.as_str().is_none() {
                return Err(format!("{label}.required entries must be strings"));
            }
        }
    }
    if let Some(props) = obj.get("properties") {
        let prop_map = props
            .as_object()
            .ok_or_else(|| format!("{label}.properties must be a JSON object"))?;
        for (k, v) in prop_map {
            validate_schema_definition(v, &format!("{label}.properties.{k}"))?;
        }
    }
    if let Some(add_props) = obj.get("additionalProperties") {
        if !add_props.is_boolean() {
            validate_schema_definition(add_props, &format!("{label}.additionalProperties"))?;
        }
    }
    if let Some(items) = obj.get("items") {
        validate_schema_definition(items, &format!("{label}.items"))?;
    }
    Ok(())
}

fn value_matches_json_type(val: &serde_json::Value, ty: &str) -> bool {
    match ty {
        "object" => val.is_object(),
        "array" => val.is_array(),
        "string" => val.is_string(),
        "number" => val.is_number(),
        "integer" => val.as_i64().is_some() || val.as_u64().is_some(),
        "boolean" => val.is_boolean(),
        "null" => val.is_null(),
        _ => false,
    }
}

fn schema_allows_null(schema: &serde_json::Value) -> bool {
    match schema.get("type") {
        Some(serde_json::Value::String(s)) => s == "null",
        Some(serde_json::Value::Array(arr)) => arr.iter().any(|t| t.as_str() == Some("null")),
        _ => false,
    }
}

fn validate_value_against_schema(
    val: &serde_json::Value,
    schema: &serde_json::Value,
    path: &str,
) -> Result<(), String> {
    if let Some(b) = schema.as_bool() {
        return if b {
            Ok(())
        } else {
            Err(format!(
                "Schema validation failed at '{path}': schema is false"
            ))
        };
    }
    let obj = schema
        .as_object()
        .ok_or_else(|| format!("Invalid schema at '{path}': expected schema object"))?;

    if let Some(ty) = obj.get("type") {
        let matched = match ty {
            serde_json::Value::String(s) => value_matches_json_type(val, s),
            serde_json::Value::Array(arr) => arr
                .iter()
                .filter_map(|x| x.as_str())
                .any(|s| value_matches_json_type(val, s)),
            _ => false,
        };
        if !matched {
            return Err(format!(
                "Schema validation failed at '{path}': expected type {ty}, got {val}"
            ));
        }
    }

    if let Some(enum_vals) = obj.get("enum").and_then(|v| v.as_array()) {
        if !enum_vals.iter().any(|candidate| candidate == val) {
            return Err(format!(
                "Schema validation failed at '{path}': value {val} is not in enum"
            ));
        }
    }

    if let Some(map) = val.as_object() {
        let props_map = obj.get("properties").and_then(|v| v.as_object());

        if let Some(req_fields) = obj.get("required").and_then(|v| v.as_array()) {
            for req in req_fields {
                if let Some(name) = req.as_str() {
                    match map.get(name) {
                        None => {
                            return Err(format!("Missing required parameter: {name}"));
                        }
                        Some(v) if v.is_null() => {
                            let null_allowed = props_map
                                .and_then(|pm| pm.get(name))
                                .is_some_and(schema_allows_null);
                            if !null_allowed {
                                return Err(format!(
                                    "Required parameter '{name}' at '{path}' cannot be null"
                                ));
                            }
                        }
                        Some(_) => {}
                    }
                }
            }
        }

        if let Some(pm) = props_map {
            for (k, prop_schema) in pm {
                if let Some(v) = map.get(k) {
                    validate_value_against_schema(v, prop_schema, &format!("{path}.{k}"))?;
                }
            }
        }

        if let Some(add_props) = obj.get("additionalProperties") {
            match add_props {
                serde_json::Value::Bool(false) => {
                    for k in map.keys() {
                        let declared = props_map.is_some_and(|pm| pm.contains_key(k));
                        if !declared {
                            return Err(format!(
                                "Schema validation failed at '{path}': additional property '{k}' is not allowed"
                            ));
                        }
                    }
                }
                serde_json::Value::Object(_) => {
                    for (k, v) in map {
                        let declared = props_map.is_some_and(|pm| pm.contains_key(k));
                        if !declared {
                            validate_value_against_schema(v, add_props, &format!("{path}.{k}"))?;
                        }
                    }
                }
                _ => {}
            }
        }
    } else if let Some(arr) = val.as_array() {
        if let Some(min_items) = obj.get("minItems").and_then(|v| v.as_u64()) {
            if (arr.len() as u64) < min_items {
                return Err(format!(
                    "Schema validation failed at '{path}': expected at least {min_items} items"
                ));
            }
        }
        if let Some(max_items) = obj.get("maxItems").and_then(|v| v.as_u64()) {
            if (arr.len() as u64) > max_items {
                return Err(format!(
                    "Schema validation failed at '{path}': expected at most {max_items} items"
                ));
            }
        }
        if let Some(item_schema) = obj.get("items") {
            for (i, item) in arr.iter().enumerate() {
                validate_value_against_schema(item, item_schema, &format!("{path}[{i}]"))?;
            }
        }
    } else if let Some(s) = val.as_str() {
        let len = s.chars().count() as u64;
        if let Some(min_len) = obj.get("minLength").and_then(|v| v.as_u64()) {
            if len < min_len {
                return Err(format!(
                    "Schema validation failed at '{path}': string length {len} < minLength {min_len}"
                ));
            }
        }
        if let Some(max_len) = obj.get("maxLength").and_then(|v| v.as_u64()) {
            if len > max_len {
                return Err(format!(
                    "Schema validation failed at '{path}': string length {len} > maxLength {max_len}"
                ));
            }
        }
    } else if let Some(n) = val.as_f64() {
        if let Some(min) = obj.get("minimum").and_then(|v| v.as_f64()) {
            if n < min {
                return Err(format!(
                    "Schema validation failed at '{path}': {n} < minimum {min}"
                ));
            }
        }
        if let Some(max) = obj.get("maximum").and_then(|v| v.as_f64()) {
            if n > max {
                return Err(format!(
                    "Schema validation failed at '{path}': {n} > maximum {max}"
                ));
            }
        }
    }

    Ok(())
}

impl AgentManifest {
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let manifest = serde_json::from_str::<Self>(raw)
            .map_err(|e| format!("Invalid AgentManifest JSON: {e}"))?;
        if manifest.app_id.trim().is_empty() {
            return Err("AgentManifest 'app_id' cannot be empty".into());
        }
        validate_schema_definition(&manifest.readable_state_schema, "readable_state_schema")?;
        for (idx, action) in manifest.actions.iter().enumerate() {
            if action.name.trim().is_empty() {
                return Err(format!("AgentManifest actions[{idx}].name cannot be empty"));
            }
            validate_schema_definition(
                &action.input_schema,
                &format!("actions[{}].input_schema", action.name),
            )?;
            validate_schema_definition(
                &action.output_schema,
                &format!("actions[{}].output_schema", action.name),
            )?;
        }
        Ok(manifest)
    }

    pub fn validate_action_call<'a>(
        &'a self,
        action_name: &str,
        params: &serde_json::Value,
    ) -> Result<&'a MiniAppActionSpec, String> {
        let action = self
            .actions
            .iter()
            .find(|a| a.name == action_name)
            .ok_or_else(|| format!("Action not declared: {action_name}"))?;

        validate_value_against_schema(params, &action.input_schema, "params")?;
        Ok(action)
    }

    pub fn execute_action(
        &self,
        action_name: &str,
        params: &serde_json::Value,
        approved: bool,
    ) -> Result<serde_json::Value, String> {
        let spec = self.validate_action_call(action_name, params)?;
        if (spec.requires_approval
            || spec.risk_level.eq_ignore_ascii_case("high")
            || spec.risk_level.eq_ignore_ascii_case("critical"))
            && !approved
        {
            return Err(format!(
                "Confirmation required for {} risk action '{}'",
                spec.risk_level, spec.name
            ));
        }
        Ok(serde_json::json!({
            "app_id": self.app_id,
            "action": spec.name,
            "risk_level": spec.risk_level,
            "approved": approved,
            "params": params,
            "status": "executed"
        }))
    }
}

impl MiniAppManifestDto {
    pub fn to_agent_manifest(&self) -> AgentManifest {
        let mut actions = Vec::new();
        for w in &self.ui_schema.widgets {
            let value_schema = match w.kind {
                MiniAppWidgetType::Counter | MiniAppWidgetType::MetricCard => {
                    serde_json::json!({ "type": "number" })
                }
                MiniAppWidgetType::Toggle => serde_json::json!({ "type": "boolean" }),
                _ => serde_json::json!({ "type": "string" }),
            };
            actions.push(MiniAppActionSpec {
                name: format!("widget:{}", w.id),
                description: w.label.clone(),
                input_schema: serde_json::json!({ "type": "object", "properties": { "value": value_schema } }),
                output_schema: serde_json::json!({ "type": "object" }),
                risk_level: "low".to_string(),
                requires_approval: false,
            });
        }
        if let Some(btn) = &self.ui_schema.main_button {
            actions.push(MiniAppActionSpec {
                name: "main_button_click".to_string(),
                description: btn.text.clone(),
                input_schema: serde_json::json!({ "type": "object" }),
                output_schema: serde_json::json!({ "type": "object" }),
                risk_level: "low".to_string(),
                requires_approval: false,
            });
        }
        if let Some(btn) = &self.ui_schema.secondary_button {
            actions.push(MiniAppActionSpec {
                name: "secondary_button_click".to_string(),
                description: btn.text.clone(),
                input_schema: serde_json::json!({ "type": "object" }),
                output_schema: serde_json::json!({ "type": "object" }),
                risk_level: "low".to_string(),
                requires_approval: false,
            });
        }
        AgentManifest {
            app_id: self.app_id.clone(),
            version: if self.version.is_empty() {
                "1.0.0".to_string()
            } else {
                self.version.clone()
            },
            readable_state_schema: serde_json::json!({ "type": "object" }),
            actions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MiniAppEntry {
    pub app_id: String,
    pub bot_user_id: i64,
    pub bot_username: String,
    pub bot_display_name: String,
    pub short_name: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub icon_emoji: String,
    #[serde(default)]
    pub web_url: String,
    #[serde(default)]
    pub ui_schema: MiniAppUiSchema,
    #[serde(default)]
    pub peer_types: Vec<String>,
    #[serde(default)]
    pub install_count: i64,
    #[serde(default)]
    pub is_installed: bool,
    #[serde(default)]
    pub has_write_access: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_chat_id: Option<i64>,
    #[serde(default)]
    pub created_by_nl: bool,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub mau_count: i64,
    #[serde(default)]
    pub is_main_app: bool,
    #[serde(default)]
    pub is_recent_used: bool,
    #[serde(default)]
    pub last_launched_at: i64,
    #[serde(default)]
    pub privacy_policy_url: String,
    #[serde(default)]
    pub app_tos_accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_manifest: Option<MiniAppCapabilityManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_url: Option<String>,
    #[serde(default)]
    pub discovered_tools: Vec<WebMcpToolDescriptor>,
    #[serde(default)]
    pub discovered_resources: Vec<MiniAppResourceSpec>,
    #[serde(default)]
    pub capabilities_updated_at: i64,
}

impl MiniAppEntry {
    pub fn deep_link(&self) -> String {
        self.deep_link_with_base("https://connect.ombhrum.com")
    }

    pub fn deep_link_with_base(&self, base_url: &str) -> String {
        let clean = base_url.trim().trim_end_matches('/');
        let base = if clean.is_empty() {
            "https://connect.ombhrum.com"
        } else {
            clean
        };
        format!(
            "{}/miniapps/{}/{}",
            base,
            self.bot_username.trim_start_matches('@'),
            self.short_name
        )
    }

    pub fn gpui_uri(&self) -> String {
        format!(
            "gpui-miniapp://{}/{}",
            self.bot_username.trim_start_matches('@'),
            self.short_name
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum MiniAppLaunchMode {
    #[default]
    #[serde(alias = "compact_sheet")]
    CompactSheet,
    #[serde(alias = "full_size")]
    FullSize,
    #[serde(alias = "full_screen")]
    FullScreen,
    #[serde(alias = "attach_menu")]
    AttachMenu,
    #[serde(alias = "menu_button")]
    MenuButton,
    #[serde(alias = "inline_keyboard")]
    InlineKeyboard,
    #[serde(alias = "direct_link")]
    DirectLink,
    #[serde(alias = "main_mini_app")]
    MainMiniApp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MiniAppInitDataDto {
    pub query_id: String,
    pub user_json: String,
    pub auth_date: i64,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_param: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_instance: Option<String>,
    pub raw_query_string: String,
    #[serde(default)]
    pub hmac_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CloudStorageItem {
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MiniAppLaunchContext {
    pub app: MiniAppEntry,
    pub companion_bot: BotRegistryEntry,
    pub companion_chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_chat_id: Option<i64>,
    #[serde(default)]
    pub launch_mode: MiniAppLaunchMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_param: Option<String>,
    #[serde(default)]
    pub init_data: MiniAppInitDataDto,
    #[serde(default)]
    pub cloud_storage: Vec<CloudStorageItem>,
    #[serde(default)]
    pub state_json: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppActionKind {
    SendData,
    WidgetEvent,
    AiCopilot,
    MainButtonClick,
    SecondaryButtonClick,
    BackButtonClick,
    SettingsButtonClick,
}

impl MiniAppActionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SendData => "send_data",
            Self::WidgetEvent => "widget_event",
            Self::AiCopilot => "ai_copilot",
            Self::MainButtonClick => "main_button_click",
            Self::SecondaryButtonClick => "secondary_button_click",
            Self::BackButtonClick => "back_button_click",
            Self::SettingsButtonClick => "settings_button_click",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MiniAppActionRequest {
    pub action_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
}

impl MiniAppActionRequest {
    pub fn send_data(data: impl Into<String>, chat_id: Option<i64>) -> Self {
        Self {
            action_type: MiniAppActionKind::SendData.as_str().to_string(),
            data: Some(data.into()),
            chat_id,
            ..Default::default()
        }
    }

    pub fn widget_event(
        widget_id: impl Into<String>,
        value: serde_json::Value,
        chat_id: Option<i64>,
    ) -> Self {
        Self {
            action_type: MiniAppActionKind::WidgetEvent.as_str().to_string(),
            widget_id: Some(widget_id.into()),
            value: Some(value),
            chat_id,
            ..Default::default()
        }
    }

    pub fn ai_copilot(prompt: impl Into<String>, chat_id: Option<i64>) -> Self {
        Self {
            action_type: MiniAppActionKind::AiCopilot.as_str().to_string(),
            prompt: Some(prompt.into()),
            chat_id,
            ..Default::default()
        }
    }

    pub fn main_button_click(chat_id: Option<i64>) -> Self {
        Self {
            action_type: MiniAppActionKind::MainButtonClick.as_str().to_string(),
            chat_id,
            ..Default::default()
        }
    }

    pub fn secondary_button_click(chat_id: Option<i64>) -> Self {
        Self {
            action_type: MiniAppActionKind::SecondaryButtonClick.as_str().to_string(),
            chat_id,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MiniAppActionResponse {
    pub ok: bool,
    pub ui_schema: MiniAppUiSchema,
    #[serde(default)]
    pub state_json: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_bot_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toast: Option<String>,
    #[serde(default)]
    pub close_app: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_reply: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CreateBotRequest {
    pub display_name: String,
    pub username: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub ai_persona: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_button_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_button_url: Option<String>,
    #[serde(default)]
    pub allow_attach_menu: bool,
    #[serde(default)]
    pub attach_peer_types: Vec<String>,
    #[serde(default)]
    pub commands: Vec<BotCommandSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolset_preset: Option<String>,
}

/// First-class Fabushi Bot creation payload (`POST /api/v1/fabushi-bots`).
/// `username` is optional; when blank, the server auto-assigns a unique `@<slug>_bot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CreateFabushiBotRequest {
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolset_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_agent: Option<crate::coding_agent_contracts::CodingAgentBotConfig>,
}

/// Partial update payload for a first-class Fabushi Bot (`PATCH /api/v1/fabushi-bots/{bot_id}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PatchFabushiBotRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolset_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_on_agent_updates: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_from_sidebar: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_agent: Option<crate::coding_agent_contracts::CodingAgentBotConfig>,
}

/// Unified first-class Fabushi Bot summary exposed over REST and cached in Desktop UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FabushiBotSummaryDto {
    pub bot_user_id: i64,
    pub owner_user_id: i64,
    pub agent_id: String,
    pub username: String,
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub avatar_shape: String,
    #[serde(default)]
    pub avatar_color: String,
    #[serde(default)]
    pub preferred_model: String,
    #[serde(default)]
    pub thinking_level: String,
    #[serde(default)]
    pub approval_mode: String,
    #[serde(default)]
    pub toolset_preset: String,
    #[serde(default)]
    pub notify_on_agent_updates: bool,
    #[serde(default)]
    pub hidden_from_sidebar: bool,
    #[serde(default)]
    pub memory_entries_count: usize,
    #[serde(default)]
    pub skills_count: usize,
    #[serde(default)]
    pub execution_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_agent: Option<crate::coding_agent_contracts::CodingAgentBotConfig>,
}

/// Safe public summary of a Fabushi Bot's trusted skill exposed for Desktop local execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PublicBotSkillSummaryDto {
    pub name: String,
    pub description: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub category: String,
}

/// Read-only public execution bundle for running any visible non-standard Fabushi Bot
/// (including official/public companion bots like `@fabushi_bot`) locally on Desktop without
/// exposing owner-private secrets, API keys, or private owner memories.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PublicBotRuntimeBundleDto {
    pub bot_user_id: i64,
    pub owner_user_id: i64,
    pub agent_id: String,
    pub username: String,
    pub display_name: String,
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    pub preferred_model: String,
    pub thinking_level: String,
    pub approval_mode: String,
    pub toolset_preset: String,
    pub is_official: bool,
    pub inline_mode_enabled: bool,
    pub commands: Vec<BotCommandSpec>,
    pub avatar_shape: String,
    pub avatar_color: String,
    pub skills: Vec<PublicBotSkillSummaryDto>,
    pub companion_apps: Vec<MiniAppEntry>,
    pub cloud_kv: std::collections::BTreeMap<String, String>,
}

/// Response returned when creating a first-class Fabushi Bot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FabushiBotCreateResponse {
    pub bot: FabushiBotSummaryDto,
    pub registry: BotRegistryEntry,
    pub bot_token: String,
    pub companion_chat_id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CreateMiniAppRequest {
    pub bot_username: String,
    pub short_name: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub icon_emoji: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_schema: Option<MiniAppUiSchema>,
    #[serde(default)]
    pub peer_types: Vec<String>,
    #[serde(default)]
    pub is_attach_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_manifest: Option<MiniAppCapabilityManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_url: Option<String>,
}

/// Request payload to update or refresh a Mini App's declarative FAMAP v1 capability manifest.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct UpdateMiniAppManifestRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_manifest: Option<MiniAppCapabilityManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_url: Option<String>,
    #[serde(default)]
    pub refresh_from_origin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NaturalLanguageCreateRequest {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NaturalLanguageCreateResponse {
    pub bot: BotRegistryEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<MiniAppEntry>,
    pub bot_token: String,
    pub companion_chat_id: i64,
    pub summary_markdown: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InstallMiniAppRequest {
    #[serde(default)]
    pub allow_write_access: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LaunchMiniAppRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    #[serde(default)]
    pub launch_mode: MiniAppLaunchMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_param: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ValidateInitDataRequest {
    pub init_data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ValidateInitDataResponse {
    pub valid: bool,
    #[serde(default)]
    pub bot_username: String,
    #[serde(default)]
    pub short_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_date: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CloudStorageSetRequest {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CloudStorageDeleteRequest {
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ChatCallbackRequest {
    pub message_id: i64,
    pub callback_data: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PeerBotActionResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<MiniAppEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_bot: Option<BotRegistryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_message_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toast: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_keyboard: Option<Vec<Vec<InlineKeyboardButton>>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BotPublicProfileDto {
    pub bot: BotRegistryEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_app: Option<MiniAppEntry>,
    #[serde(default)]
    pub apps: Vec<MiniAppEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_chat_id: Option<i64>,
    #[serde(default)]
    pub has_started_chat: bool,
    #[serde(default)]
    pub allows_write_to_pm: bool,
    #[serde(default)]
    pub app_tos_accepted: bool,
    #[serde(default)]
    pub is_blocked: bool,
    #[serde(default)]
    pub is_muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CanSendMessageResponse {
    #[serde(default)]
    pub can_send: bool,
    #[serde(default)]
    pub allows_write_to_pm: bool,
    #[serde(default)]
    pub has_started_chat: bool,
    #[serde(default)]
    pub is_blocked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AllowSendMessageRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_app_name: Option<String>,
    #[serde(default)]
    pub from_attachment_menu: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AllowSendMessageResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_message_id: Option<i64>,
    #[serde(default)]
    pub service_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AcceptMiniAppTosRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_write_access: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BlockBotRequest {
    #[serde(default)]
    pub blocked: bool,
}

/// Validates a Telegram bot username (5-32 ASCII alphanumeric/underscore chars, ends with `bot`).
pub fn validate_bot_username(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_start_matches('@');
    if trimmed.len() < 5 || trimmed.len() > 32 {
        return Err("Bot username must be 5-32 characters long".to_string());
    }
    let bytes = trimmed.as_bytes();
    if !bytes[0].is_ascii_alphabetic() {
        return Err("Bot username must start with an ASCII letter".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("Bot username may only contain letters, digits, and underscores".to_string());
    }
    if !trimmed.to_ascii_lowercase().ends_with("bot") {
        return Err(
            "Sorry, the username must end in 'bot' (e.g. 'TetrisBot' or 'tetris_bot')".to_string(),
        );
    }
    Ok(trimmed.to_string())
}

/// Validates and normalizes a Mini App `short_name` (`2-32` chars `[a-zA-Z0-9_-]`).
pub fn validate_miniapp_short_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() < 2 || trimmed.len() > 32 {
        return Err("Mini App short_name must be 2-32 characters long".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Mini App short_name may only contain letters, digits, '_' or '-'".to_string());
    }
    Ok(trimmed.to_string())
}

/// Validates a bot slash command (`1-32` lowercase alphanumeric/underscore chars).
pub fn validate_bot_command(raw: &str) -> Result<String, String> {
    let clean = raw.trim().trim_start_matches('/');
    if clean.is_empty() || clean.len() > 32 {
        return Err("Bot command must be 1-32 characters long".to_string());
    }
    if !clean
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err("Bot command must contain only lowercase letters, digits, or '_'".to_string());
    }
    Ok(clean.to_string())
}

/// Enforces Telegram CloudStorage limits (`1024` keys, `128B` key, `4096B` value, `5MB` total).
pub fn validate_cloud_storage_entry(
    key: &str,
    value: &str,
    existing: &[CloudStorageItem],
) -> Result<(), String> {
    if key.is_empty() || key.len() > CLOUD_STORAGE_MAX_KEY_BYTES {
        return Err(format!(
            "CloudStorage key must be 1..={} bytes (got {})",
            CLOUD_STORAGE_MAX_KEY_BYTES,
            key.len()
        ));
    }
    if value.len() > CLOUD_STORAGE_MAX_VALUE_BYTES {
        return Err(format!(
            "CloudStorage value exceeds {} bytes limit (got {})",
            CLOUD_STORAGE_MAX_VALUE_BYTES,
            value.len()
        ));
    }
    let existing_pos = existing.iter().position(|item| item.key == key);
    if existing_pos.is_none() && existing.len() >= CLOUD_STORAGE_MAX_KEYS {
        return Err(format!(
            "CloudStorage max keys limit ({}) exceeded",
            CLOUD_STORAGE_MAX_KEYS
        ));
    }
    let other_bytes: usize = existing
        .iter()
        .filter(|item| item.key != key)
        .map(|item| item.key.len() + item.value.len())
        .sum();
    let total_bytes = other_bytes + key.len() + value.len();
    if total_bytes > CLOUD_STORAGE_MAX_TOTAL_BYTES {
        return Err(format!(
            "CloudStorage 5MB quota exceeded ({} > {})",
            total_bytes, CLOUD_STORAGE_MAX_TOTAL_BYTES
        ));
    }
    Ok(())
}

/// Parses `gpui-miniapp://bot/short`, `/miniapps/bot/short`, `http(s)://host/miniapps/bot/short`,
/// or `https://t.me/bot/short?startapp=xyz` into `(bot_username, short_name, start_param)`.
pub fn parse_miniapp_uri(raw: &str) -> Option<(String, String, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (path_part, query_part) = match trimmed.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (trimmed, None),
    };

    let start_param = query_part.and_then(|q| {
        q.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            if k == "startapp" || k == "start_param" {
                let val = v.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
            None
        })
    });

    let rest = if let Some(after) = path_part.strip_prefix("gpui-miniapp://") {
        after
    } else if let Some(idx) = path_part.find("/miniapps/") {
        &path_part[idx + "/miniapps/".len()..]
    } else if let Some(after) = path_part
        .strip_prefix("https://connect.ombhrum.com/")
        .or_else(|| path_part.strip_prefix("http://connect.ombhrum.com/"))
        .or_else(|| path_part.strip_prefix("https://t.me/"))
        .or_else(|| path_part.strip_prefix("http://t.me/"))
        .or_else(|| path_part.strip_prefix("t.me/"))
    {
        after
    } else {
        return None;
    };

    let mut segments = rest.trim_matches('/').split('/').filter(|s| !s.is_empty());
    let bot = segments.next()?.trim_start_matches('@').to_string();
    let short = segments.next()?.to_string();
    if bot.is_empty() || short.is_empty() {
        return None;
    }
    Some((bot, short, start_param))
}

/// Returns `true` when `raw` targets a known retired/dead Mini App placeholder host
/// (such as `dharma.fabushi.app`, which has no live DNS record).
pub fn is_dead_placeholder_miniapp_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port.split(':').next().unwrap_or("");
    host == "dharma.fabushi.app"
}

/// Returns `true` when `raw` is the server's own canonical Mini App wrapper endpoint
/// (`/miniapps/{bot_username}/{short_name}` or `http(s)://<host>/miniapps/{bot_username}/{short_name}`,
/// ignoring trailing slashes, query parameters, and fragments, and requiring no extra subpath).
pub fn is_canonical_miniapp_wrapper_url(
    raw: &str,
    bot_username: &str,
    short_name: &str,
) -> bool {
    let clean_bot = bot_username.trim().trim_start_matches('@');
    let clean_short = short_name.trim();
    if clean_bot.is_empty() || clean_short.is_empty() {
        return false;
    }
    let trimmed = raw.trim();
    let before_frag = trimmed.split('#').next().unwrap_or("");
    let before_query = before_frag.split('?').next().unwrap_or("");
    let lower = before_query.to_ascii_lowercase();
    let path = if lower.starts_with("https://") {
        let after = &before_query[8..];
        let Some(slash) = after.find('/') else {
            return false;
        };
        &after[slash..]
    } else if lower.starts_with("http://") {
        let after = &before_query[7..];
        let Some(slash) = after.find('/') else {
            return false;
        };
        &after[slash..]
    } else if before_query.starts_with('/') {
        before_query
    } else {
        return false;
    };

    let trimmed_path = path.trim_end_matches('/');
    let prefix = "/miniapps/";
    if trimmed_path.len() <= prefix.len()
        || !trimmed_path[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        return false;
    }
    let mut segments = trimmed_path[prefix.len()..].split('/');
    let Some(seg_bot) = segments.next() else {
        return false;
    };
    let Some(seg_short) = segments.next() else {
        return false;
    };
    if segments.next().is_some() {
        return false;
    }
    seg_bot
        .trim_start_matches('@')
        .eq_ignore_ascii_case(clean_bot)
        && seg_short.eq_ignore_ascii_case(clean_short)
}

/// Validates a concrete Mini App `web_app.url` deep-link override (`http(s)://...` or `/path...`),
/// rejecting wrapper URIs (`gpui-miniapp://`, `tg://`, `t.me/`), retired dead placeholder hosts
/// (`dharma.fabushi.app`), and unsafe schemes (`javascript:`, `data:`, `file:`, `//`).
pub fn sanitize_webapp_custom_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) || trimmed.contains('\\') {
        return None;
    }
    if is_dead_placeholder_miniapp_url(trimmed) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("gpui-miniapp://")
        || lower.starts_with("tg://")
        || lower.starts_with("https://t.me/")
        || lower.starts_with("http://t.me/")
        || lower == "https://t.me"
        || lower == "http://t.me"
        || lower.starts_with("t.me/")
    {
        return None;
    }
    if let Some(rest) = lower.strip_prefix("https://") {
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            return None;
        }
        return Some(format!("https://{}", &trimmed[8..]));
    }
    if let Some(rest) = lower.strip_prefix("http://") {
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            return None;
        }
        return Some(format!("http://{}", &trimmed[7..]));
    }
    if trimmed.starts_with('/')
        && !trimmed.starts_with("//")
        && !trimmed.starts_with("/\\")
        && !trimmed.contains('\\')
    {
        return Some(trimmed.to_string());
    }
    None
}

// ============================================================================
// Fabushi AI-Native Mini-App Protocol (FAMAP v1) Capability & Sync Contracts
// ============================================================================

/// Canonical schema version for Fabushi AI-Native Mini-App Protocol (FAMAP v1) manifests.
pub const FAMAP_MANIFEST_SCHEMA_VERSION: u32 = 1;

fn default_manifest_schema_version() -> u32 {
    FAMAP_MANIFEST_SCHEMA_VERSION
}

/// Execution surface declared by a Mini App tool in FAMAP v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppExecutionSurface {
    #[default]
    #[serde(alias = "webmcp")]
    WebMcp,
    ServerAction,
    Hybrid,
    #[serde(rename = "headless_wasm", alias = "wasm_headless", alias = "wasm")]
    HeadlessWasm,
}

/// Preferred client UI presentation mode when an AI agent invokes a Mini App tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppUiMode {
    Silent,
    #[default]
    Pip,
    Expanded,
}

/// User-approval requirement declared by a Mini App tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppApprovalPolicy {
    #[default]
    Never,
    ConfirmOnce,
    Always,
}

/// Routing aggressiveness for a companion bot bound to a Mini App.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppRoutingPolicy {
    ExplicitOnly,
    #[default]
    DomainAssist,
    PrimaryDomainSurface,
}

/// Behavioral and risk annotations for a Mini App tool (aligned with MCP/WebMCP hints).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MiniAppToolAnnotations {
    #[serde(default, alias = "readOnly", alias = "readOnlyHint")]
    pub read_only: bool,
    #[serde(default, alias = "destructiveHint")]
    pub destructive: bool,
    #[serde(default, alias = "idempotentHint")]
    pub idempotent: bool,
    #[serde(default, alias = "openWorld", alias = "openWorldHint")]
    pub open_world: bool,
    #[serde(default, alias = "requiresApproval")]
    pub requires_approval: MiniAppApprovalPolicy,
}

/// Canonical FAMAP v1 declarative tool specification in a Mini App capability manifest.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MiniAppToolSpec {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, alias = "inputSchema")]
    pub input_schema: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "outputSchema")]
    pub output_schema: Option<serde_json::Value>,
    #[serde(default)]
    pub annotations: MiniAppToolAnnotations,
    #[serde(default, alias = "executionSurface")]
    pub execution_surface: MiniAppExecutionSurface,
    #[serde(default, alias = "uiMode")]
    pub ui_mode: MiniAppUiMode,
    #[serde(default)]
    pub intents: Vec<String>,
    #[serde(default)]
    pub examples: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "serverActionPath")]
    pub server_action_path: Option<String>,
}

impl MiniAppToolSpec {
    /// Projects this declarative tool specification into a runtime [`WebMcpToolDescriptor`].
    pub fn to_webmcp_descriptor(&self) -> WebMcpToolDescriptor {
        WebMcpToolDescriptor::from(self)
    }
}

/// Inspectable/readable resource declared or registered by a Mini App under FAMAP v1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppResourceSpec {
    #[serde(default)]
    pub uri: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, alias = "mimeType")]
    pub mime_type: String,
    #[serde(default = "default_true", alias = "readOnly")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "inlinePreview")]
    pub inline_preview: Option<String>,
}

impl Default for MiniAppResourceSpec {
    fn default() -> Self {
        Self {
            uri: String::new(),
            name: String::new(),
            description: String::new(),
            mime_type: String::new(),
            read_only: true,
            inline_preview: None,
        }
    }
}

/// Canonical FAMAP v1 declarative capability manifest (`/.well-known/fabushi-miniapp.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MiniAppCapabilityManifest {
    #[serde(default = "default_manifest_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub routing_policy: MiniAppRoutingPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_action_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_schema: Option<serde_json::Value>,
    #[serde(default)]
    pub tools: Vec<MiniAppToolSpec>,
    #[serde(default)]
    pub resources: Vec<MiniAppResourceSpec>,
    #[serde(default)]
    pub domain_keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_guidance: Option<String>,
}

impl Default for MiniAppCapabilityManifest {
    fn default() -> Self {
        Self {
            schema_version: default_manifest_schema_version(),
            app_id: None,
            short_name: None,
            title: None,
            description: None,
            routing_policy: MiniAppRoutingPolicy::default(),
            server_action_url: None,
            state_schema: None,
            tools: Vec::new(),
            resources: Vec::new(),
            domain_keywords: Vec::new(),
            prompt_guidance: None,
        }
    }
}

/// Structured follow-up action button returned inside a [`MiniAppRichToolResult`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MiniAppRichActionButton {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub action_type: String,
    #[serde(default)]
    pub payload: String,
}

/// Structured rich result envelope returned by a FAMAP v1 Mini App tool (WebMCP or ServerAction).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MiniAppRichToolResult {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub data: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_summary: Option<serde_json::Value>,
    #[serde(default)]
    pub buttons: Vec<MiniAppRichActionButton>,
    #[serde(default)]
    pub media_urls: Vec<String>,
}

/// Proactive Client -> Server capability sync payload (`WsClientFrame::MiniAppCapabilitiesSync`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MiniAppCapabilitiesSyncPayload {
    #[serde(default)]
    pub bot_username: String,
    #[serde(default)]
    pub short_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iframe_origin: Option<String>,
    #[serde(default)]
    pub tools: Vec<WebMcpToolDescriptor>,
    #[serde(default)]
    pub resources: Vec<MiniAppResourceSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_summary: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_version: Option<u32>,
}

// ============================================================================
// Universal Mini App WebMCP & Human Takeover Contracts
// ============================================================================

/// Descriptor of a WebMCP tool exposed by a Mini App (`navigator.modelContext`) or host fallback.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WebMcpToolDescriptor {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, alias = "inputSchema")]
    pub input_schema: serde_json::Value,
    #[serde(default, alias = "readOnly", alias = "readOnlyHint")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, alias = "destructiveHint")]
    pub destructive: bool,
    #[serde(default, alias = "idempotentHint")]
    pub idempotent: bool,
    #[serde(default, alias = "requiresApproval")]
    pub requires_approval: MiniAppApprovalPolicy,
    #[serde(default)]
    pub intents: Vec<String>,
    #[serde(default)]
    pub examples: Vec<String>,
    #[serde(default, alias = "executionSurface")]
    pub execution_surface: MiniAppExecutionSurface,
    #[serde(default, alias = "uiMode")]
    pub ui_mode: MiniAppUiMode,
}

impl WebMcpToolDescriptor {
    /// Creates a minimal WebMCP tool descriptor with FAMAP v1 defaults for optional fields.
    pub fn basic(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: serde_json::Value,
        read_only: bool,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            read_only,
            ..Default::default()
        }
    }

    /// Converts this runtime WebMCP descriptor into a canonical FAMAP v1 [`MiniAppToolSpec`].
    pub fn to_tool_spec(&self) -> MiniAppToolSpec {
        MiniAppToolSpec {
            name: self.name.clone(),
            title: self.title.clone().unwrap_or_default(),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
            output_schema: None,
            annotations: MiniAppToolAnnotations {
                read_only: self.read_only,
                destructive: self.destructive,
                idempotent: self.idempotent,
                open_world: false,
                requires_approval: self.requires_approval,
            },
            execution_surface: self.execution_surface,
            ui_mode: self.ui_mode,
            intents: self.intents.clone(),
            examples: self.examples.clone(),
            server_action_path: None,
        }
    }
}

impl From<&MiniAppToolSpec> for WebMcpToolDescriptor {
    fn from(spec: &MiniAppToolSpec) -> Self {
        Self {
            name: spec.name.clone(),
            description: spec.description.clone(),
            input_schema: spec.input_schema.clone(),
            read_only: spec.annotations.read_only,
            title: (!spec.title.trim().is_empty()).then(|| spec.title.clone()),
            destructive: spec.annotations.destructive,
            idempotent: spec.annotations.idempotent,
            requires_approval: spec.annotations.requires_approval,
            intents: spec.intents.clone(),
            examples: spec.examples.clone(),
            execution_surface: spec.execution_surface,
            ui_mode: spec.ui_mode,
        }
    }
}

/// Live AI/user control state of an attached or floating Mini App.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppControlMode {
    #[default]
    Idle,
    AiControlling,
    WaitingForTakeover,
    UserTakeover,
}

/// Command dispatched from server AI tool execution to a connected desktop client Mini App WebView.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MiniAppWebMcpCommand {
    pub request_id: String,
    pub bot_username: String,
    pub short_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default)]
    pub chat_id: i64,
    #[serde(default)]
    pub bot_user_id: i64,
    #[serde(default)]
    pub app_title: String,
    /// `"discover"` | `"call_tool"` | `"get_state"` | `"read_resource"` | `"request_takeover"` | `"manage_tabs"`
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub arguments: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_uri: Option<String>,
}

/// Response returned from the client Mini App WebView back to the server WebMCP broker.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MiniAppWebMcpResponse {
    pub request_id: String,
    pub ok: bool,
    #[serde(default)]
    pub result: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub tools: Vec<WebMcpToolDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_summary: Option<serde_json::Value>,
    #[serde(default)]
    pub control_mode: MiniAppControlMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Vec<MiniAppResourceSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "observedOrigin")]
    pub observed_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "iframeOrigin")]
    pub iframe_origin: Option<String>,
    #[serde(default, alias = "appReady")]
    pub app_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "executionSurface")]
    pub execution_surface: Option<MiniAppExecutionSurface>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "tabId")]
    pub tab_id: Option<String>,
}

/// Human takeover / handback lifecycle event emitted by the desktop client for a Mini App.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MiniAppTakeoverEvent {
    pub bot_username: String,
    pub short_name: String,
    #[serde(default)]
    pub chat_id: i64,
    #[serde(default)]
    pub bot_user_id: i64,
    pub mode: MiniAppControlMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_snapshot: Option<serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws::WsClientFrame;

    #[test]
    fn test_sanitize_webapp_custom_url_blocks_origin_escape_and_control_chars() {
        assert_eq!(sanitize_webapp_custom_url("/\\evil.com/phish"), None);
        assert_eq!(sanitize_webapp_custom_url("/\\\\evil.com/phish"), None);
        assert_eq!(sanitize_webapp_custom_url("/safe/path\\..\\evil"), None);
        assert_eq!(sanitize_webapp_custom_url("https://\\evil.com"), None);
        assert_eq!(sanitize_webapp_custom_url("http://\\evil.com"), None);
        assert_eq!(sanitize_webapp_custom_url("https://good.com\\@evil.com"), None);
        assert_eq!(sanitize_webapp_custom_url("http://good.com\\@evil.com"), None);
        assert_eq!(sanitize_webapp_custom_url("/path\r\nInjected"), None);
        assert_eq!(sanitize_webapp_custom_url("/path\0nul"), None);
        assert_eq!(sanitize_webapp_custom_url("//evil.com/phish"), None);
        assert_eq!(
            sanitize_webapp_custom_url("/miniapps/demo/page?tab=1"),
            Some("/miniapps/demo/page?tab=1".to_string())
        );
        assert_eq!(
            sanitize_webapp_custom_url("https://connect.ombhrum.com/app/home"),
            Some("https://connect.ombhrum.com/app/home".to_string())
        );
        assert_eq!(sanitize_webapp_custom_url("https://dharma.fabushi.app"), None);
        assert_eq!(sanitize_webapp_custom_url("https://dharma.fabushi.app/miniapp?v=1"), None);
        assert_eq!(sanitize_webapp_custom_url("http://DHARMA.FABUSHI.APP:80/"), None);
    }

    #[test]
    fn test_is_dead_placeholder_and_canonical_wrapper_urls() {
        assert!(is_dead_placeholder_miniapp_url("https://dharma.fabushi.app"));
        assert!(is_dead_placeholder_miniapp_url("http://dharma.fabushi.app/app"));
        assert!(!is_dead_placeholder_miniapp_url("https://dharma.fabushi.app.example.com"));
        assert!(!is_dead_placeholder_miniapp_url(
            "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi"
        ));

        assert!(is_canonical_miniapp_wrapper_url(
            "/miniapps/fabushi_bot/fabushi",
            "fabushi_bot",
            "fabushi"
        ));
        assert!(is_canonical_miniapp_wrapper_url(
            "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi/?startapp=zen#tgWebAppData=1",
            "@fabushi_bot",
            "fabushi"
        ));
        assert!(is_canonical_miniapp_wrapper_url(
            "http://127.0.0.1:8080/miniapps/FABUSHI_BOT/FABUSHI",
            "fabushi_bot",
            "fabushi"
        ));
        assert!(!is_canonical_miniapp_wrapper_url(
            "/miniapps/fabushi_bot/fabushi/subpage",
            "fabushi_bot",
            "fabushi"
        ));
        assert!(!is_canonical_miniapp_wrapper_url(
            "/miniapps/other_bot/fabushi",
            "fabushi_bot",
            "fabushi"
        ));
        assert!(!is_canonical_miniapp_wrapper_url(
            "http://34.46.77.133/",
            "fabushi_bot",
            "fabushi"
        ));
    }

    #[test]
    fn test_famap_v1_enums_serde_and_defaults() {
        assert_eq!(
            MiniAppExecutionSurface::default(),
            MiniAppExecutionSurface::WebMcp
        );
        assert_eq!(MiniAppUiMode::default(), MiniAppUiMode::Pip);
        assert_eq!(
            MiniAppApprovalPolicy::default(),
            MiniAppApprovalPolicy::Never
        );
        assert_eq!(
            MiniAppRoutingPolicy::default(),
            MiniAppRoutingPolicy::DomainAssist
        );

        let surfaces = [
            (MiniAppExecutionSurface::WebMcp, "\"web_mcp\""),
            (MiniAppExecutionSurface::ServerAction, "\"server_action\""),
            (MiniAppExecutionSurface::Hybrid, "\"hybrid\""),
            (MiniAppExecutionSurface::HeadlessWasm, "\"headless_wasm\""),
        ];
        for (variant, expected_json) in surfaces {
            assert_eq!(serde_json::to_string(&variant).unwrap(), expected_json);
            assert_eq!(
                serde_json::from_str::<MiniAppExecutionSurface>(expected_json).unwrap(),
                variant
            );
        }
        assert_eq!(
            serde_json::from_str::<MiniAppExecutionSurface>("\"webmcp\"").unwrap(),
            MiniAppExecutionSurface::WebMcp
        );
        assert_eq!(
            serde_json::from_str::<MiniAppExecutionSurface>("\"wasm_headless\"").unwrap(),
            MiniAppExecutionSurface::HeadlessWasm
        );
        assert_eq!(
            serde_json::from_str::<MiniAppExecutionSurface>("\"wasm\"").unwrap(),
            MiniAppExecutionSurface::HeadlessWasm
        );

        let ui_modes = [
            (MiniAppUiMode::Silent, "\"silent\""),
            (MiniAppUiMode::Pip, "\"pip\""),
            (MiniAppUiMode::Expanded, "\"expanded\""),
        ];
        for (variant, expected_json) in ui_modes {
            assert_eq!(serde_json::to_string(&variant).unwrap(), expected_json);
            assert_eq!(
                serde_json::from_str::<MiniAppUiMode>(expected_json).unwrap(),
                variant
            );
        }

        let approvals = [
            (MiniAppApprovalPolicy::Never, "\"never\""),
            (MiniAppApprovalPolicy::ConfirmOnce, "\"confirm_once\""),
            (MiniAppApprovalPolicy::Always, "\"always\""),
        ];
        for (variant, expected_json) in approvals {
            assert_eq!(serde_json::to_string(&variant).unwrap(), expected_json);
            assert_eq!(
                serde_json::from_str::<MiniAppApprovalPolicy>(expected_json).unwrap(),
                variant
            );
        }

        let routing = [
            (MiniAppRoutingPolicy::ExplicitOnly, "\"explicit_only\""),
            (MiniAppRoutingPolicy::DomainAssist, "\"domain_assist\""),
            (
                MiniAppRoutingPolicy::PrimaryDomainSurface,
                "\"primary_domain_surface\"",
            ),
        ];
        for (variant, expected_json) in routing {
            assert_eq!(serde_json::to_string(&variant).unwrap(), expected_json);
            assert_eq!(
                serde_json::from_str::<MiniAppRoutingPolicy>(expected_json).unwrap(),
                variant
            );
        }
    }

    #[test]
    fn test_famap_v1_capability_manifest_roundtrip_and_defaults() {
        let minimal_manifest: MiniAppCapabilityManifest = serde_json::from_str("{}").unwrap();
        assert_eq!(minimal_manifest, MiniAppCapabilityManifest::default());
        assert_eq!(minimal_manifest.schema_version, FAMAP_MANIFEST_SCHEMA_VERSION);
        assert_eq!(
            minimal_manifest.routing_policy,
            MiniAppRoutingPolicy::DomainAssist
        );
        assert!(minimal_manifest.tools.is_empty());
        assert!(minimal_manifest.resources.is_empty());

        let minimal_resource: MiniAppResourceSpec = serde_json::from_str("{}").unwrap();
        assert_eq!(minimal_resource, MiniAppResourceSpec::default());
        assert!(minimal_resource.read_only);

        let camel_resource: MiniAppResourceSpec = serde_json::from_str(
            r#"{"uri":"miniapp://fabushi/sutras","name":"Sutras","mimeType":"application/json"}"#,
        )
        .unwrap();
        assert_eq!(camel_resource.mime_type, "application/json");
        assert!(camel_resource.read_only);

        let hinted_annotations: MiniAppToolAnnotations = serde_json::from_str(
            r#"{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":true}"#,
        )
        .unwrap();
        assert!(hinted_annotations.read_only);
        assert!(!hinted_annotations.destructive);
        assert!(hinted_annotations.idempotent);
        assert!(hinted_annotations.open_world);
        assert_eq!(
            hinted_annotations.requires_approval,
            MiniAppApprovalPolicy::Never
        );

        let manifest = MiniAppCapabilityManifest {
            schema_version: 1,
            app_id: Some("app_fabushi".to_string()),
            short_name: Some("fabushi".to_string()),
            title: Some("全球法布施".to_string()),
            description: Some("向全球发送佛经与修持记录".to_string()),
            routing_policy: MiniAppRoutingPolicy::PrimaryDomainSurface,
            server_action_url: Some(
                "https://fabushi.example.com/api/v1/fabushi-miniapp/agent-action".to_string(),
            ),
            state_schema: Some(serde_json::json!({
                "type": "object",
                "properties": { "is_transferring": { "type": "boolean" } }
            })),
            tools: vec![MiniAppToolSpec {
                name: "fabushi_send_dharma".to_string(),
                title: "发送法布施".to_string(),
                description: "向全球或指定国家发送经典法布施".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "sutra": { "type": "string", "enum": ["金刚经", "心经"] },
                        "target_country": { "type": "string" }
                    }
                }),
                output_schema: Some(serde_json::json!({ "type": "object" })),
                annotations: MiniAppToolAnnotations {
                    read_only: false,
                    destructive: false,
                    idempotent: false,
                    open_world: true,
                    requires_approval: MiniAppApprovalPolicy::Never,
                },
                execution_surface: MiniAppExecutionSurface::Hybrid,
                ui_mode: MiniAppUiMode::Pip,
                intents: vec!["发送金刚经".to_string(), "布施佛经".to_string()],
                examples: vec!["帮我向全球发送金刚经".to_string()],
                server_action_path: Some("/send-dharma".to_string()),
            }],
            resources: vec![MiniAppResourceSpec {
                uri: "miniapp://fabushi/sutras".to_string(),
                name: "经典目录".to_string(),
                description: "8部标准佛经列表".to_string(),
                mime_type: "application/json".to_string(),
                read_only: true,
                inline_preview: Some("金刚经, 心经".to_string()),
            }],
            domain_keywords: vec!["金刚经".to_string(), "法布施".to_string()],
            prompt_guidance: Some("直接调用 fabushi_send_dharma".to_string()),
        };

        let encoded = serde_json::to_string(&manifest).unwrap();
        let decoded: MiniAppCapabilityManifest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, manifest);
    }

    #[test]
    fn test_famap_v1_rich_result_update_request_and_sync_payload_roundtrip() {
        let rich = MiniAppRichToolResult {
            ok: true,
            summary: "已开始向全球发送《金刚经》".to_string(),
            data: serde_json::json!({ "sutra": "金刚经", "country": "GLOBAL" }),
            state_summary: Some(serde_json::json!({ "is_transferring": true })),
            buttons: vec![MiniAppRichActionButton {
                text: "查看地球实时传输".to_string(),
                action_type: "open_miniapp".to_string(),
                payload: "gpui-miniapp://fabushi_bot/fabushi".to_string(),
            }],
            media_urls: vec!["https://fabushi.example.com/cards/lotus.png".to_string()],
        };
        let encoded = serde_json::to_string(&rich).unwrap();
        assert_eq!(
            serde_json::from_str::<MiniAppRichToolResult>(&encoded).unwrap(),
            rich
        );
        let minimal_rich: MiniAppRichToolResult = serde_json::from_str("{}").unwrap();
        assert_eq!(minimal_rich, MiniAppRichToolResult::default());

        let update_req = UpdateMiniAppManifestRequest {
            capability_manifest: Some(MiniAppCapabilityManifest::default()),
            manifest_url: Some("https://fabushi.example.com/.well-known/fabushi-miniapp.json".into()),
            refresh_from_origin: true,
        };
        let encoded_req = serde_json::to_string(&update_req).unwrap();
        assert_eq!(
            serde_json::from_str::<UpdateMiniAppManifestRequest>(&encoded_req).unwrap(),
            update_req
        );
        let minimal_req: UpdateMiniAppManifestRequest = serde_json::from_str("{}").unwrap();
        assert!(!minimal_req.refresh_from_origin);
        assert!(minimal_req.capability_manifest.is_none());
        assert!(minimal_req.manifest_url.is_none());
    }

    #[test]
    fn test_legacy_webmcp_payloads_deserialize_backward_compatibly() {
        // Legacy WebMcpToolDescriptor missing all 8 FAMAP v1 fields.
        let legacy_tool_json = r#"{
            "name": "get_state",
            "description": "Read current Mini App UI state",
            "input_schema": { "type": "object" },
            "read_only": true
        }"#;
        let tool: WebMcpToolDescriptor = serde_json::from_str(legacy_tool_json).unwrap();
        assert_eq!(tool.name, "get_state");
        assert!(tool.read_only);
        assert_eq!(tool.title, None);
        assert!(!tool.destructive);
        assert!(!tool.idempotent);
        assert_eq!(tool.requires_approval, MiniAppApprovalPolicy::Never);
        assert!(tool.intents.is_empty());
        assert!(tool.examples.is_empty());
        assert_eq!(tool.execution_surface, MiniAppExecutionSurface::WebMcp);
        assert_eq!(tool.ui_mode, MiniAppUiMode::Pip);

        // Legacy MiniAppWebMcpCommand missing resource_uri and app_id.
        let legacy_cmd_json = r#"{
            "request_id": "req_1",
            "bot_username": "fabushi_bot",
            "short_name": "fabushi",
            "chat_id": 42,
            "bot_user_id": 777002,
            "app_title": "全球法布施",
            "operation": "discover",
            "arguments": {}
        }"#;
        let cmd: MiniAppWebMcpCommand = serde_json::from_str(legacy_cmd_json).unwrap();
        assert_eq!(cmd.operation, "discover");
        assert_eq!(cmd.resource_uri, None);
        assert_eq!(cmd.app_id, None);
        let legacy_reencoded = serde_json::to_string(&cmd).unwrap();
        assert!(
            !legacy_reencoded.contains("\"app_id\""),
            "None app_id must be skipped in serialized JSON"
        );

        // New read_resource command roundtrip with app_id.
        let read_res_cmd = MiniAppWebMcpCommand {
            request_id: "req_2".to_string(),
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            app_id: Some("com.fabushi.global-dharma".to_string()),
            operation: "read_resource".to_string(),
            resource_uri: Some("miniapp://fabushi/sutras".to_string()),
            ..Default::default()
        };
        let encoded_cmd = serde_json::to_string(&read_res_cmd).unwrap();
        assert!(encoded_cmd.contains("\"app_id\":\"com.fabushi.global-dharma\""));
        assert_eq!(
            serde_json::from_str::<MiniAppWebMcpCommand>(&encoded_cmd).unwrap(),
            read_res_cmd
        );

        // Legacy MiniAppWebMcpResponse missing resources, observed_origin, iframe_origin, app_ready.
        let legacy_resp_json = r#"{
            "request_id": "req_1",
            "ok": true,
            "result": { "ready": true },
            "tools": [
                { "name": "get_state", "description": "Read state", "input_schema": {}, "read_only": true }
            ],
            "state_summary": { "active_tab": "home" },
            "control_mode": "ai_controlling"
        }"#;
        let resp: MiniAppWebMcpResponse = serde_json::from_str(legacy_resp_json).unwrap();
        assert!(resp.ok);
        assert_eq!(resp.tools.len(), 1);
        assert_eq!(resp.resources, None);
        assert_eq!(resp.observed_origin, None);
        assert_eq!(resp.iframe_origin, None);
        assert!(!resp.app_ready);
        assert_eq!(resp.execution_surface, None);

        // Full FAMAP v1 MiniAppWebMcpResponse roundtrip.
        let famap_resp = MiniAppWebMcpResponse {
            request_id: "req_3".to_string(),
            ok: true,
            result: serde_json::json!({ "ok": true }),
            error: None,
            tools: vec![WebMcpToolDescriptor::basic(
                "fabushi_send_dharma",
                "Send sutra",
                serde_json::json!({ "type": "object" }),
                false,
            )],
            state_summary: Some(serde_json::json!({ "is_transferring": true })),
            control_mode: MiniAppControlMode::AiControlling,
            resources: Some(vec![MiniAppResourceSpec {
                uri: "miniapp://fabushi/sutras".to_string(),
                name: "Sutras".to_string(),
                description: "Sutra catalog".to_string(),
                mime_type: "application/json".to_string(),
                read_only: true,
                inline_preview: None,
            }]),
            observed_origin: Some("https://fabushi.example.com".to_string()),
            iframe_origin: Some("https://fabushi.example.com".to_string()),
            app_ready: true,
            execution_surface: Some(MiniAppExecutionSurface::HeadlessWasm),
            tab_id: Some("tab_demo_1".to_string()),
        };
        let encoded_resp = serde_json::to_string(&famap_resp).unwrap();
        assert_eq!(
            serde_json::from_str::<MiniAppWebMcpResponse>(&encoded_resp).unwrap(),
            famap_resp
        );
    }

    #[test]
    fn test_legacy_miniapp_entry_and_create_request_backward_compat() {
        let legacy_entry_json = r#"{
            "app_id": "app_legacy",
            "bot_user_id": 100,
            "bot_username": "demo_bot",
            "bot_display_name": "Demo Bot",
            "short_name": "demo",
            "title": "Demo App",
            "description": "Legacy app",
            "web_url": "https://demo.example.com"
        }"#;
        let entry: MiniAppEntry = serde_json::from_str(legacy_entry_json).unwrap();
        assert_eq!(entry.app_id, "app_legacy");
        assert!(entry.capability_manifest.is_none());
        assert!(entry.manifest_url.is_none());
        assert!(entry.discovered_tools.is_empty());
        assert!(entry.discovered_resources.is_empty());
        assert_eq!(entry.capabilities_updated_at, 0);

        let full_entry = MiniAppEntry {
            capability_manifest: Some(MiniAppCapabilityManifest::default()),
            manifest_url: Some("https://demo.example.com/.well-known/fabushi-miniapp.json".into()),
            discovered_tools: vec![WebMcpToolDescriptor::basic(
                "demo_action",
                "Run demo",
                serde_json::json!({ "type": "object" }),
                false,
            )],
            discovered_resources: vec![MiniAppResourceSpec {
                uri: "miniapp://demo/items".to_string(),
                name: "Items".to_string(),
                ..Default::default()
            }],
            capabilities_updated_at: 1_765_000_000,
            ..entry
        };
        let encoded_entry = serde_json::to_string(&full_entry).unwrap();
        assert_eq!(
            serde_json::from_str::<MiniAppEntry>(&encoded_entry).unwrap(),
            full_entry
        );

        let legacy_create_json = r#"{
            "bot_username": "demo_bot",
            "short_name": "demo",
            "title": "Demo App"
        }"#;
        let create_req: CreateMiniAppRequest = serde_json::from_str(legacy_create_json).unwrap();
        assert_eq!(create_req.short_name, "demo");
        assert!(create_req.capability_manifest.is_none());
        assert!(create_req.manifest_url.is_none());

        let famap_create_req = CreateMiniAppRequest {
            capability_manifest: Some(MiniAppCapabilityManifest::default()),
            manifest_url: Some("https://demo.example.com/.well-known/fabushi-miniapp.json".into()),
            ..create_req
        };
        let encoded_create = serde_json::to_string(&famap_create_req).unwrap();
        assert_eq!(
            serde_json::from_str::<CreateMiniAppRequest>(&encoded_create).unwrap(),
            famap_create_req
        );
    }

    #[test]
    fn test_ws_client_frame_miniapp_capabilities_sync_and_legacy_compat() {
        let sync_payload = MiniAppCapabilitiesSyncPayload {
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            observed_origin: Some("https://fabushi.example.com".to_string()),
            iframe_origin: Some("https://fabushi.example.com".to_string()),
            tools: vec![WebMcpToolDescriptor {
                name: "fabushi_send_dharma".to_string(),
                description: "Send dharma".to_string(),
                input_schema: serde_json::json!({ "type": "object" }),
                read_only: false,
                title: Some("发送法布施".to_string()),
                destructive: false,
                idempotent: false,
                requires_approval: MiniAppApprovalPolicy::Never,
                intents: vec!["发送金刚经".to_string()],
                examples: vec!["发送金刚经".to_string()],
                execution_surface: MiniAppExecutionSurface::Hybrid,
                ui_mode: MiniAppUiMode::Pip,
            }],
            resources: vec![MiniAppResourceSpec {
                uri: "miniapp://fabushi/sutras".to_string(),
                name: "Sutras".to_string(),
                description: "8 sutras".to_string(),
                mime_type: "application/json".to_string(),
                read_only: true,
                inline_preview: Some("金刚经".to_string()),
            }],
            state_summary: Some(serde_json::json!({ "active_tab": "home" })),
            manifest_version: Some(1),
        };

        let frame = WsClientFrame::MiniAppCapabilitiesSync(sync_payload);
        let encoded = serde_json::to_string(&frame).unwrap();
        assert!(encoded.contains(r#""type":"MiniAppCapabilitiesSync""#));
        assert!(encoded.contains(r#""payload":"#));
        assert_eq!(
            serde_json::from_str::<WsClientFrame>(&encoded).unwrap(),
            frame
        );

        // Verify legacy WsClientFrame::MiniAppWebMcpResult JSON still deserializes cleanly.
        let legacy_frame_json = r#"{
            "type": "MiniAppWebMcpResult",
            "payload": {
                "request_id": "req_legacy",
                "ok": true,
                "result": {},
                "tools": [
                    { "name": "get_state", "description": "Read", "input_schema": {}, "read_only": true }
                ],
                "control_mode": "idle"
            }
        }"#;
        let decoded: WsClientFrame = serde_json::from_str(legacy_frame_json).unwrap();
        match decoded {
            WsClientFrame::MiniAppWebMcpResult(resp) => {
                assert_eq!(resp.request_id, "req_legacy");
                assert!(resp.ok);
                assert_eq!(resp.tools.len(), 1);
                assert!(resp.resources.is_none());
                assert!(!resp.app_ready);
            }
            other => panic!("expected MiniAppWebMcpResult, got {other:?}"),
        }
    }

    #[test]
    fn test_webmcp_descriptor_and_tool_spec_conversion() {
        let spec = MiniAppToolSpec {
            name: "order_coffee".to_string(),
            title: "Order Coffee".to_string(),
            description: "Place a coffee order".to_string(),
            input_schema: serde_json::json!({ "type": "object" }),
            output_schema: None,
            annotations: MiniAppToolAnnotations {
                read_only: false,
                destructive: false,
                idempotent: false,
                open_world: true,
                requires_approval: MiniAppApprovalPolicy::ConfirmOnce,
            },
            execution_surface: MiniAppExecutionSurface::ServerAction,
            ui_mode: MiniAppUiMode::Expanded,
            intents: vec!["buy coffee".to_string()],
            examples: vec!["order an oat latte".to_string()],
            server_action_path: Some("/orders".to_string()),
        };

        let desc = spec.to_webmcp_descriptor();
        assert_eq!(desc.name, "order_coffee");
        assert_eq!(desc.title.as_deref(), Some("Order Coffee"));
        assert!(!desc.read_only);
        assert_eq!(desc.requires_approval, MiniAppApprovalPolicy::ConfirmOnce);
        assert_eq!(desc.execution_surface, MiniAppExecutionSurface::ServerAction);
        assert_eq!(desc.ui_mode, MiniAppUiMode::Expanded);

        let roundtrip_spec = desc.to_tool_spec();
        assert_eq!(roundtrip_spec.name, spec.name);
        assert_eq!(roundtrip_spec.title, spec.title);
        assert_eq!(
            roundtrip_spec.annotations.requires_approval,
            MiniAppApprovalPolicy::ConfirmOnce
        );
        assert_eq!(roundtrip_spec.intents, spec.intents);
    }

    #[test]
    fn test_head_cases_sutra_and_crew_avatar_shape_validation() {
        let sutra_tokens = [
            "sutra:shakya",
            "sutra:guanyin",
            "sutra:manjushri",
            "sutra:vimalakirti",
            "sutra:ksitigarbha",
            "sutra:ananda",
            "sutra:kasyapa",
            "sutra:sudhana",
            "sutra:bodhidharma",
            "sutra:budai",
            "sutra:weituo",
            "sutra:longnv",
        ];
        let crew_tokens = [
            "headcase:astro",
            "headcase:noir",
            "headcase:mecha",
            "headcase:botanist",
            "headcase:kitsune",
            "headcase:ronin",
            "headcase:oracle",
            "headcase:diver",
            "headcase:phantom",
            "headcase:aviator",
            "headcase:alchemist",
            "headcase:chef",
            "headcase:tiger",
            "headcase:catbot",
            "headcase:turtle",
            "headcase:shaman",
            "headcase:vinyl",
            "headcase:glitch",
        ];
        for tok in sutra_tokens.iter().chain(crew_tokens.iter()) {
            assert!(
                is_valid_openbot_avatar_shape(tok),
                "{tok} must pass proto validation"
            );
            assert_eq!(normalize_fabushi_avatar_shape(tok, "bot-1"), *tok);
            let upper = tok.to_ascii_uppercase();
            assert_eq!(normalize_fabushi_avatar_shape(&upper, "bot-1"), *tok);
        }
        assert!(is_valid_openbot_avatar_shape("sutra"));
        assert!(is_valid_openbot_avatar_shape("headcase"));
        assert!(is_valid_openbot_avatar_shape("plush:nexo"));
        assert!(is_valid_openbot_avatar_shape("bloub:fantome"));
        assert_eq!(normalize_fabushi_avatar_shape("classic", "bot-1"), "classic");

        for bad in [
            "sutra:",
            "headcase:",
            "sutra:../etc",
            "headcase:bad/path",
            "sutra:foo..bar",
            "headcase:UPPER",
            "sutra:a b",
        ] {
            assert!(
                !is_valid_openbot_avatar_shape(bad),
                "{bad} must be rejected"
            );
        }
        assert_ne!(
            normalize_fabushi_avatar_shape("sutra:../etc", "bot-1"),
            "sutra:../etc"
        );
    }

    #[test]
    fn test_prism_avatar_shape_and_color_validation() {
        for tok in PRISM_AVATAR_SHAPES {
            assert!(
                is_valid_openbot_avatar_shape(tok),
                "{tok} must pass proto validation"
            );
            assert_eq!(normalize_fabushi_avatar_shape(tok, "bot-1"), tok);
            let upper = tok.to_ascii_uppercase();
            assert_eq!(normalize_fabushi_avatar_shape(&upper, "bot-1"), tok);
        }
        assert!(is_valid_openbot_avatar_shape("prism"));
        for bad in ["prism:", "prism:../etc", "prism:bad/path", "prism:a b"] {
            assert!(
                !is_valid_openbot_avatar_shape(bad),
                "{bad} must be rejected"
            );
        }
        for col in PRISM_AVATAR_COLOR_IDS {
            assert_eq!(normalize_fabushi_avatar_color(col, "bot-1"), col);
            let upper = col.to_ascii_uppercase();
            assert_eq!(normalize_fabushi_avatar_color(&upper, "bot-1"), col);
        }
    }

    #[test]
    fn test_candy_avatar_shape_and_color_validation() {
        for tok in CANDY_AVATAR_SHAPES {
            assert!(
                is_valid_openbot_avatar_shape(tok),
                "{tok} must pass proto validation"
            );
            assert_eq!(normalize_fabushi_avatar_shape(tok, "bot-1"), tok);
            let upper = tok.to_ascii_uppercase();
            assert_eq!(normalize_fabushi_avatar_shape(&upper, "bot-1"), tok);
        }
        assert!(is_valid_openbot_avatar_shape("candy"));
        for bad in ["candy:", "candy:../etc", "candy:bad/path", "candy:a b"] {
            assert!(
                !is_valid_openbot_avatar_shape(bad),
                "{bad} must be rejected"
            );
        }
        for col in CANDY_AVATAR_COLOR_IDS {
            assert_eq!(normalize_fabushi_avatar_color(col, "bot-1"), col);
            let upper = col.to_ascii_uppercase();
            assert_eq!(normalize_fabushi_avatar_color(&upper, "bot-1"), col);
        }
    }
}
