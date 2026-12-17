//! Declarative FAMAP v1 Capability Manifest and canonical scripture/package/country
//! lookup helpers for 全球法布施 (`@fabushi_bot/fabushi`).
//!
//! Pure-Rust module (zero server-only dependencies) so it compiles cleanly for both
//! `wasm32-unknown-unknown` and native server targets. All sutra enums, package names,
//! domain keywords, and resource previews are dynamically derived from `crate::sutras`
//! to guarantee zero catalog drift.

use serde_json::{json, Map, Value};

use crate::countries::{all_countries, country_by_code};
use crate::sutras::{
    all_dharma_packages, all_sutras, format_leaderboard_bytes, DharmaPackage, Sutra,
};

pub const FABUSHI_MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const FABUSHI_MINIAPP_APP_ID: &str = "fabushi_bot/fabushi";
pub const FABUSHI_MINIAPP_SHORT_NAME: &str = "fabushi";
pub const FABUSHI_MINIAPP_TITLE: &str = "全球法布施";
pub const FABUSHI_MINIAPP_DESCRIPTION: &str =
    "全球法布施与净心禅室 — 3D/2D地球弘法传递、八部经典诵读、禅坐敲木鱼与全球修行榜单";
pub const FABUSHI_WELL_KNOWN_MANIFEST_PATH: &str = "/.well-known/fabushi-miniapp.json";
pub const FABUSHI_AGENT_ACTION_PATH: &str = "/api/v1/fabushi-miniapp/agent-action";

/// Returns canonical full-title and English aliases for a built-in sutra ID.
pub fn sutra_aliases(sutra_id: &str) -> &'static [&'static str] {
    match sutra_id {
        "diamond_sutra" => &["金刚般若波罗蜜经", "Diamond Sutra"],
        "heart_sutra" => &["般若波罗蜜多心经", "Heart Sutra"],
        "lotus_sutra" => &["妙法莲华经", "Lotus Sutra"],
        "avatamsaka_sutra" => &["大方广佛华严经", "Avatamsaka Sutra"],
        "surangama_sutra" => &["大佛顶首楞严经", "Surangama Sutra"],
        "yuanjue_sutra" => &["大方广圆觉修多罗了义经", "Yuanjue Sutra"],
        "vimalakirti_sutra" => &["维摩诘所说经", "Vimalakirti Sutra"],
        "ksitigarbha_sutra" => &["地藏菩萨本愿经", "Ksitigarbha Sutra"],
        _ => &[],
    }
}

/// Strips Chinese/ASCII book-title brackets, quotes, and whitespace from a scripture query.
pub fn normalize_scripture_query(raw: &str) -> String {
    raw.chars()
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(
                    c,
                    '《' | '》'
                        | '〈'
                        | '〉'
                        | '<'
                        | '>'
                        | '"'
                        | '\''
                        | '“'
                        | '”'
                        | '「'
                        | '」'
                        | '『'
                        | '』'
                        | '【'
                        | '】'
                        | '['
                        | ']'
                        | '('
                        | ')'
                )
        })
        .collect()
}

fn is_specific_substring_query(clean: &str) -> bool {
    let char_count = clean.chars().count();
    if clean.is_ascii() {
        char_count >= 4
    } else {
        char_count >= 2
    }
}

/// Fuzzy-matches a user-supplied sutra name, canonical ID, book-title wrapped name
/// (e.g. `《金刚经》`), or full classical title against the 8 canonical sutras in `sutras.rs`.
///
/// Returns `None` for any scripture not present in `all_sutras()` (no silent fallback).
pub fn find_sutra_fuzzy(query: &str) -> Option<&'static Sutra> {
    let clean = normalize_scripture_query(query);
    if clean.is_empty() {
        return None;
    }
    let lower = clean.to_ascii_lowercase();
    let sutras = all_sutras();

    // Pass 1: exact title, ID, or canonical alias match.
    if let Some(found) = sutras.iter().find(|s| {
        s.title == clean
            || s.id.eq_ignore_ascii_case(&clean)
            || sutra_aliases(&s.id)
                .iter()
                .any(|alias| normalize_scripture_query(alias).eq_ignore_ascii_case(&clean))
    }) {
        return Some(found);
    }

    // Pass 2: query contains a canonical sutra title (e.g. "发送金刚经" -> "金刚经").
    if let Some(found) = sutras.iter().find(|s| clean.contains(&s.title)) {
        return Some(found);
    }

    if !is_specific_substring_query(&clean) {
        return None;
    }

    // Pass 3: canonical sutra title contains a specific query (e.g. "金刚" -> "金刚经").
    let title_matches: Vec<&'static Sutra> = sutras
        .iter()
        .filter(|s| s.title.contains(&clean))
        .collect();
    if title_matches.len() == 1 {
        return Some(title_matches[0]);
    }

    // Pass 4: unambiguous canonical alias match (e.g. "diamond" or "本愿经").
    let alias_matches: Vec<&'static Sutra> = sutras
        .iter()
        .filter(|s| {
            sutra_aliases(&s.id).iter().any(|alias| {
                let norm_alias = normalize_scripture_query(alias).to_ascii_lowercase();
                norm_alias.contains(&lower) || lower.contains(&norm_alias)
            })
        })
        .collect();
    if alias_matches.len() == 1 {
        return Some(alias_matches[0]);
    }

    None
}

/// Fuzzy-matches a user-supplied R2 Dharma package key or display name against `all_dharma_packages()`.
pub fn find_dharma_package_fuzzy(query: &str) -> Option<&'static DharmaPackage> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean = normalize_scripture_query(trimmed);
    let lower = clean.to_ascii_lowercase();
    let packages = all_dharma_packages();

    if let Some(found) = packages
        .iter()
        .find(|p| p.key == trimmed || p.display_name == trimmed || p.display_name == clean)
    {
        return Some(found);
    }

    if !is_specific_substring_query(&clean) {
        return None;
    }

    packages.iter().find(|p| {
        let norm_name = normalize_scripture_query(&p.display_name).to_ascii_lowercase();
        let norm_key = normalize_scripture_query(&p.key).to_ascii_lowercase();
        norm_name.contains(&lower)
            || lower.contains(&norm_name)
            || norm_key.contains(&lower)
    })
}

/// Resolves a target country string (`ALL`, `全球`, ISO codes like `CN`/`US`, Chinese/English
/// country names, or comma-separated lists like `CN,JP`) against `crate::countries`.
pub fn resolve_country_targets(raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(vec!["ALL".to_string()]);
    }

    let mut resolved: Vec<String> = Vec::new();
    for part in trimmed.split([',', '，', '、', ';', '；']) {
        let seg = part.trim();
        if seg.is_empty() {
            continue;
        }
        let upper = seg.to_ascii_uppercase();
        if matches!(upper.as_str(), "ALL" | "WORLD" | "GLOBAL")
            || matches!(seg, "全球" | "全世界" | "全部" | "所有国家" | "全球所有节点")
        {
            return Ok(vec!["ALL".to_string()]);
        }

        let matched_code = if crate::countries::country_name_zh_fast(&upper).is_some() {
            Some(upper)
        } else if let Some(c) = country_by_code(&upper) {
            Some(c.code.clone())
        } else {
            let seg_lower = seg.to_ascii_lowercase();
            all_countries()
                .iter()
                .find(|c| {
                    c.name_zh == seg
                        || c.name_en.eq_ignore_ascii_case(seg)
                        || c.capital.eq_ignore_ascii_case(seg)
                })
                .or_else(|| {
                    if seg.chars().count() < 2 {
                        return None;
                    }
                    all_countries().iter().find(|c| {
                        c.name_zh.contains(seg)
                            || c.name_en.to_ascii_lowercase().contains(&seg_lower)
                    })
                })
                .map(|c| c.code.clone())
        };

        let Some(code) = matched_code else {
            return Err(format!(
                "未找到目标国家/地区节点「{seg}」，请传入 ALL 或两位 ISO 国家代码（如 CN / US / JP / SG）"
            ));
        };
        if !resolved.contains(&code) {
            resolved.push(code);
        }
    }

    if resolved.is_empty() {
        Ok(vec!["ALL".to_string()])
    } else {
        Ok(resolved)
    }
}

fn default_balanced_speed_limit_kbps() -> u32 {
    2048
}

fn trim_speed_decimals(val: f64) -> String {
    let s = format!("{val:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Maximum configurable outbound sending speed cap in KiB/s (`1_048_576` KiB/s = 1 GiB/s; `0` = unlimited).
pub const MAX_BROADCAST_SPEED_LIMIT_KBPS: u32 = 1_048_576;

/// Canonical configurable broadcast speed gear & bandwidth pacing parameters shared by
/// FAMAP manifest, server agent actions, and the MiniApp WASM/WebMCP runtime.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BroadcastConfig {
    pub speed_preset: String,
    pub speed_preset_label: String,
    /// Target outbound sending speed cap in KiB/s (`0` = unlimited / full line speed; `1024` = 1 MB/s).
    #[serde(default = "default_balanced_speed_limit_kbps")]
    pub speed_limit_kbps: u32,
    pub global_concurrency: u8,
    pub sustain_bursts: u8,
    pub wheel_rounds_per_burst: u8,
    pub wheel_interval_ms: u32,
    pub wheel_standalone_bursts: u8,
    pub field_interval_ms: u32,
    pub field_standalone_pulses: u8,
    pub loop_interval_secs: u32,
    pub max_rounds: u32,
}

impl BroadcastConfig {
    pub fn from_preset(raw: &str) -> Self {
        let lower = raw.trim().to_ascii_lowercase();
        let trimmed = raw.trim();
        let canonical = match lower.as_str() {
            "gentle" | "slow" | "calm" | "meditate" => "gentle",
            "swift" | "fast" | "rapid" | "high" => "swift",
            "turbo" | "max" | "ultra" | "extreme" | "full" | "unlimited" => "turbo",
            _ if matches!(trimmed, "舒缓" | "舒缓静心" | "静心" | "慢" | "慢速") => "gentle",
            _ if matches!(trimmed, "疾速" | "疾速精进" | "快速" | "快" | "高速") => "swift",
            _ if matches!(trimmed, "全速" | "全速极涌" | "极速" | "最高" | "满速" | "不限速") => "turbo",
            _ => "balanced",
        };
        match canonical {
            "gentle" => Self {
                speed_preset: "gentle".to_string(),
                speed_preset_label: "🕯️ 舒缓静心".to_string(),
                speed_limit_kbps: 256,
                global_concurrency: 1,
                sustain_bursts: 0,
                wheel_rounds_per_burst: 2,
                wheel_interval_ms: 900,
                wheel_standalone_bursts: 4,
                field_interval_ms: 1400,
                field_standalone_pulses: 6,
                loop_interval_secs: 5,
                max_rounds: 0,
            },
            "swift" => Self {
                speed_preset: "swift".to_string(),
                speed_preset_label: "🚀 疾速精进".to_string(),
                speed_limit_kbps: 10_240,
                global_concurrency: 8,
                sustain_bursts: 0,
                wheel_rounds_per_burst: 8,
                wheel_interval_ms: 220,
                wheel_standalone_bursts: 6,
                field_interval_ms: 420,
                field_standalone_pulses: 8,
                loop_interval_secs: 1,
                max_rounds: 0,
            },
            "turbo" => Self {
                speed_preset: "turbo".to_string(),
                speed_preset_label: "🔥 全速极涌".to_string(),
                speed_limit_kbps: 0,
                global_concurrency: 16,
                sustain_bursts: 0,
                wheel_rounds_per_burst: 16,
                wheel_interval_ms: 100,
                wheel_standalone_bursts: 8,
                field_interval_ms: 220,
                field_standalone_pulses: 12,
                loop_interval_secs: 0,
                max_rounds: 0,
            },
            _ => Self {
                speed_preset: "balanced".to_string(),
                speed_preset_label: "⚡ 标准均衡".to_string(),
                speed_limit_kbps: 2048,
                global_concurrency: 4,
                sustain_bursts: 0,
                wheel_rounds_per_burst: 4,
                wheel_interval_ms: 450,
                wheel_standalone_bursts: 4,
                field_interval_ms: 800,
                field_standalone_pulses: 6,
                loop_interval_secs: 2,
                max_rounds: 0,
            },
        }
    }

    /// Formats `speed_limit_kbps` into a human-readable Chinese/SI rate label.
    pub fn format_speed_limit(&self) -> String {
        if self.speed_limit_kbps == 0 {
            return "不限速（全速）".to_string();
        }
        if self.speed_limit_kbps >= 1_048_576 {
            format!("{} GB/s", trim_speed_decimals(self.speed_limit_kbps as f64 / 1_048_576.0))
        } else if self.speed_limit_kbps >= 1024 {
            format!("{} MB/s", trim_speed_decimals(self.speed_limit_kbps as f64 / 1024.0))
        } else {
            format!("{} KB/s", self.speed_limit_kbps)
        }
    }

    fn matches_preset_core(&self, preset: &Self) -> bool {
        self.speed_limit_kbps == preset.speed_limit_kbps
            && self.global_concurrency == preset.global_concurrency
            && self.sustain_bursts == preset.sustain_bursts
            && self.wheel_rounds_per_burst == preset.wheel_rounds_per_burst
            && self.wheel_interval_ms == preset.wheel_interval_ms
            && self.field_interval_ms == preset.field_interval_ms
    }

    pub fn refresh_preset_label(&mut self) {
        for name in ["gentle", "balanced", "swift", "turbo"] {
            let candidate = Self::from_preset(name);
            if self.matches_preset_core(&candidate) {
                self.speed_preset = candidate.speed_preset;
                self.speed_preset_label = candidate.speed_preset_label;
                return;
            }
        }
        self.speed_preset = "custom".to_string();
        self.speed_preset_label = "🎛️ 自定义".to_string();
    }
}

fn read_u64_arg(args: &Value, keys: &[&str]) -> Option<u64> {
    let map = args.as_object()?;
    for key in keys {
        if let Some(val) = map.get(*key) {
            if let Some(n) = val.as_u64() {
                return Some(n);
            }
            if let Some(n) = val.as_i64() {
                if n >= 0 {
                    return Some(n as u64);
                }
            }
            if let Some(f) = val.as_f64() {
                if f.is_finite() && f >= 0.0 {
                    return Some(f.round() as u64);
                }
            }
            if let Some(s) = val.as_str() {
                if let Ok(f) = s.trim().parse::<f64>() {
                    if f.is_finite() && f >= 0.0 {
                        return Some(f.round() as u64);
                    }
                }
            }
        }
    }
    None
}

fn read_f64_arg(args: &Value, keys: &[&str]) -> Option<f64> {
    let map = args.as_object()?;
    for key in keys {
        if let Some(val) = map.get(*key) {
            if let Some(f) = val.as_f64() {
                if f.is_finite() && f >= 0.0 {
                    return Some(f);
                }
            }
            if let Some(s) = val.as_str() {
                if let Ok(f) = s.trim().parse::<f64>() {
                    if f.is_finite() && f >= 0.0 {
                        return Some(f);
                    }
                }
            }
        }
    }
    None
}

/// Resolves a normalized, safely clamped `BroadcastConfig` from AI tool arguments
/// (supporting both `snake_case` and `camelCase`, preset names, and free bandwidth overrides).
pub fn resolve_broadcast_config(args: &Value, base: Option<&BroadcastConfig>) -> BroadcastConfig {
    let preset_arg = args
        .as_object()
        .and_then(|m| {
            m.get("speed_preset")
                .or_else(|| m.get("speedPreset"))
                .or_else(|| m.get("preset"))
                .or_else(|| m.get("gear"))
                .or_else(|| m.get("speed"))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut cfg = if let Some(p) = preset_arg {
        if p.eq_ignore_ascii_case("custom") || p == "自定义" {
            base.cloned().unwrap_or_else(|| BroadcastConfig::from_preset("balanced"))
        } else {
            BroadcastConfig::from_preset(p)
        }
    } else {
        base.cloned().unwrap_or_else(|| BroadcastConfig::from_preset("balanced"))
    };

    if let Some(v) = read_u64_arg(
        args,
        &[
            "speed_limit_kbps",
            "speedLimitKbps",
            "target_speed_kbps",
            "targetSpeedKbps",
            "rate_limit_kbps",
            "rateLimitKbps",
            "max_speed_kbps",
            "maxSpeedKbps",
        ],
    ) {
        cfg.speed_limit_kbps = v.min(MAX_BROADCAST_SPEED_LIMIT_KBPS as u64) as u32;
    } else if let Some(mbps) = read_f64_arg(
        args,
        &[
            "speed_limit_mbps",
            "speedLimitMbps",
            "target_speed_mbps",
            "targetSpeedMbps",
            "rate_limit_mbps",
            "rateLimitMbps",
            "max_speed_mbps",
            "maxSpeedMbps",
        ],
    ) {
        cfg.speed_limit_kbps = if mbps <= 0.0 {
            0
        } else {
            (mbps * 1024.0)
                .round()
                .clamp(1.0, MAX_BROADCAST_SPEED_LIMIT_KBPS as f64) as u32
        };
    } else if let Some(bps) = read_u64_arg(
        args,
        &[
            "speed_limit_bps",
            "speedLimitBps",
            "target_speed_bps",
            "targetSpeedBps",
        ],
    ) {
        cfg.speed_limit_kbps = if bps == 0 {
            0
        } else {
            ((bps.saturating_add(512)) / 1024).clamp(1, MAX_BROADCAST_SPEED_LIMIT_KBPS as u64) as u32
        };
    }

    if let Some(v) = read_u64_arg(
        args,
        &["global_concurrency", "globalConcurrency", "concurrency"],
    ) {
        cfg.global_concurrency = (v as u8).clamp(1, 24);
    }
    if let Some(v) = read_u64_arg(args, &["sustain_bursts", "sustainBursts"]) {
        cfg.sustain_bursts = (v as u8).clamp(0, 8);
    }
    if let Some(v) = read_u64_arg(
        args,
        &[
            "wheel_rounds_per_burst",
            "wheelRoundsPerBurst",
            "loopback_rounds_per_burst",
        ],
    ) {
        cfg.wheel_rounds_per_burst = (v as u8).clamp(1, 32);
    }
    if let Some(v) = read_u64_arg(
        args,
        &["wheel_interval_ms", "wheelIntervalMs", "loopback_interval_ms"],
    ) {
        cfg.wheel_interval_ms = (v as u32).clamp(50, 5_000);
    }
    if let Some(v) = read_u64_arg(
        args,
        &["wheel_standalone_bursts", "wheelStandaloneBursts"],
    ) {
        cfg.wheel_standalone_bursts = (v as u8).clamp(1, 64);
    }
    if let Some(v) = read_u64_arg(args, &["field_interval_ms", "fieldIntervalMs"]) {
        cfg.field_interval_ms = (v as u32).clamp(100, 5_000);
    }
    if let Some(v) = read_u64_arg(
        args,
        &["field_standalone_pulses", "fieldStandalonePulses"],
    ) {
        cfg.field_standalone_pulses = (v as u8).clamp(1, 64);
    }
    if let Some(v) = read_u64_arg(
        args,
        &["loop_interval_secs", "loopIntervalSecs", "interval_secs", "intervalSecs"],
    ) {
        cfg.loop_interval_secs = (v as u32).clamp(0, 86_400);
    }
    if let Some(v) = read_u64_arg(args, &["max_rounds", "maxRounds"]) {
        cfg.max_rounds = (v as u32).clamp(0, 100_000);
    }
    cfg.refresh_preset_label();
    cfg
}

fn push_unique(out: &mut Vec<String>, item: impl Into<String>) {
    let val = item.into();
    let trimmed = val.trim();
    if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
        out.push(trimmed.to_string());
    }
}

fn build_domain_keywords() -> Vec<String> {
    let mut keywords = Vec::new();
    // Stay strictly within FAMAP `MAX_MANIFEST_KEYWORDS = 64` so `sanitize_manifest`
    // never truncates any canonical sutra or R2 package:
    // 36 core/loop/file terms + 8 sutra titles + 8 Chinese full-title aliases + 12 R2 packages = 64.
    for base in [
        "全球法布施",
        "法布施",
        "布施",
        "佛经",
        "经文",
        "经典",
        "传经",
        "发送文件",
        "发文件",
        "发送本地文件",
        "布施文件",
        "上传文件",
        "循环发送",
        "循环布施",
        "持续发送",
        "自动发送",
        "批量发送",
        "僧伽吒经",
        "诵经",
        "弘法",
        "禅室",
        "禅修",
        "共修",
        "木鱼",
        "功德",
        "法宝",
        "一门深入",
        "藏经阁",
        "转经轮",
        "dharma",
        "sutra",
        "fabushi",
        "zen",
        "send file",
        "loop send",
        "auto broadcast",
    ] {
        push_unique(&mut keywords, base);
    }

    for sutra in all_sutras() {
        push_unique(&mut keywords, &sutra.title);
        if let Some(&cn_alias) = sutra_aliases(&sutra.id).first() {
            push_unique(&mut keywords, cn_alias);
        }
    }

    for pkg in all_dharma_packages() {
        push_unique(&mut keywords, &pkg.display_name);
    }

    keywords
}

/// Returns the canonical FAMAP v1 declarative capability manifest for 全球法布施 (`@fabushi_bot/fabushi`).
///
/// When `base_url` is provided (e.g. `Some("http://127.0.0.1:18090")`), `server_action_url` is
/// populated as `{base_url}/api/v1/fabushi-miniapp/agent-action` for headless `hybrid` tool failover.
pub fn fabushi_miniapp_capability_manifest(base_url: Option<&str>) -> Value {
    let sutras = all_sutras();
    let packages = all_dharma_packages();

    let sutra_titles: Vec<String> = sutras.iter().map(|s| s.title.clone()).collect();
    let sutra_titles_joined = sutra_titles.join("、");
    let package_names: Vec<String> = packages.iter().map(|p| p.display_name.clone()).collect();

    let sutras_inline_preview = format!(
        "{} 部规范佛经：{}",
        sutras.len(),
        sutras
            .iter()
            .map(|s| format!("{}({})", s.title, s.category))
            .collect::<Vec<_>>()
            .join("、")
    );
    let packages_inline_preview = format!(
        "{} 个 R2 法宝包：{}",
        packages.len(),
        packages
            .iter()
            .map(|p| format!("{}({})", p.display_name, format_leaderboard_bytes(p.size_bytes)))
            .collect::<Vec<_>>()
            .join("；")
    );

    let send_dharma_tool = json!({
            "name": "fabushi_send_dharma",
            "title": "发起全球法布施（支持内置经典、本机/自定义文件、自定义经文与持续循环发送）",
            "description": format!(
                "向全球 249+ 国家/地区节点或指定国家发送佛经或文件法布施，支持：1) 8 部内置规范佛经（{}）；2) 12 个 R2 法宝包；3) 直接发送本机文件或内联构造文件（通过 file_path 或 file_name + file_text / file_base64，无需弹出系统文件选择器，支持 .txt/.md/.pdf/.zip/图片/音频等，在线 WebView、离线 .fapp 与无头服务端均可用）；4) 任意网上下载或用户提供的非内置经文（custom_title + custom_text，如《僧伽吒经》）；5) 持续自动循环发送（looping=true，可选 interval_secs 与 max_rounds）。",
                sutra_titles_joined
            ),
            "input_schema": {
                "type": "object",
                "properties": {
                    "sutra": {
                        "type": "string",
                        "description": format!("要布施的 8 部内置规范佛经名称（与 dharma_package / file_path / file_name / custom_text 择一，默认 心经）。可选：{}。若要布施内置 8 部以外的经典（如《僧伽吒经》），请使用 custom_title + custom_text 或直接发送文件。", sutra_titles_joined),
                        "enum": sutra_titles
                    },
                    "dharma_package": {
                        "type": "string",
                        "description": "要布施的 12 种 R2 法宝包名称或对象键（可选）",
                        "enum": package_names
                    },
                    "file_path": {
                        "type": "string",
                        "description": "要直接法布施或载入的本机文件路径（无文件大小上限，宿主零拷贝安全流式直传，无需弹出系统文件选择器或操作电脑；支持任意音频/视频/文档/压缩包，并可组合 target_country、looping、attach_only）"
                    },
                    "attach_only": {
                        "type": "boolean",
                        "description": "仅将本机文件直接放入/载入小程序界面暂不启动发送（默认 false，传入 true 时仅载入文件）"
                    },
                    "file_name": {
                        "type": "string",
                        "description": "直接构造/发送自定义文件时的文件名（Inline/custom file name, e.g. 经文.txt or 法宝.pdf; pair with file_text or file_base64 without OS File Picker）"
                    },
                    "file_text": {
                        "type": "string",
                        "description": "内联 UTF-8 文本文件内容（Inline UTF-8 text content paired with file_name, combinable with target_country & looping）"
                    },
                    "file_base64": {
                        "type": "string",
                        "description": "内联二进制或文本文件的 Base64 内容（Inline Base64-encoded file bytes paired with file_name and optional file_mime_type, without OS File Picker）"
                    },
                    "file_mime_type": {
                        "type": "string",
                        "description": "可选文件 MIME 类型（Optional MIME type, e.g. text/plain, application/pdf, application/zip, image/png, audio/mpeg）"
                    },
                    "custom_title": {
                        "type": "string",
                        "description": "自定义或网上下载经文的经名/标题（如 僧伽吒经，与 custom_text 搭配使用，将在地球法光状态栏和功德回执中显示）"
                    },
                    "custom_text": {
                        "type": "string",
                        "description": "自定义或网上下载的完整/节选经文文本、佛号、回向文字或法宝链接（支持任意非内置经典，如《僧伽吒经》全文）"
                    },
                    "target_country": {
                        "type": "string",
                        "description": "目标国家/地区 ISO 两位代码或中文名，ALL 代表全球 249+ 节点，NONE 表示仅运行本地转经轮/场能（默认 ALL，如 CN / US / JP / SG）",
                        "default": "ALL"
                    },
                    "local_loopback": {
                        "type": "boolean",
                        "description": "是否开启本地转经轮（离线原生 127.0.0.1 UDP 回环 / 在线浏览器 MessageChannel 字节回环，可单开或与全球叠加）"
                    },
                    "field_energy": {
                        "type": "boolean",
                        "description": "是否开启本地场能模式（离线局域网 UDP 广播 / 在线本地共振场能脉冲，可单开或与全球叠加）"
                    },
                    "speed_preset": {
                        "type": "string",
                        "enum": ["gentle", "balanced", "swift", "turbo", "custom"],
                        "description": "按发送网速划分的四档预设：gentle(舒缓静心 256 KB/s · 1并发)、balanced(标准均衡 2 MB/s · 4并发，默认)、swift(疾速精进 10 MB/s · 8并发)、turbo(全速极涌 不限速 · 16并发) 或 custom(自定义网速)"
                    },
                    "speed_limit_kbps": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 1048576,
                        "description": "全球直发目标发送网速上限（单位 KB/s，1024 = 1 MB/s，0 表示不限速全速直发，默认按所选档位，可自由调节）"
                    },
                    "speed_limit_mbps": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 1024,
                        "description": "可选发送网速上限（单位 MB/s，支持小数如 1.5、5、20，0 表示不限速；与 speed_limit_kbps 二选一）"
                    },
                    "global_concurrency": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 24,
                        "description": "全球直发同时并发发送的国家数量（1-24，与发送网速协同调速）"
                    },
                    "sustain_bursts": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 8,
                        "description": "单个国家额外续传次数（0-8，默认 0 表示每国完整发送 1 次）"
                    },
                    "wheel_rounds_per_burst": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 32,
                        "description": "本地转经轮每批真实回环圈数（1-32）"
                    },
                    "wheel_interval_ms": {
                        "type": "integer",
                        "minimum": 50,
                        "maximum": 5000,
                        "description": "本地转经轮批次间隔毫秒数（50-5000）"
                    },
                    "wheel_standalone_bursts": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 64,
                        "description": "仅开本地转经轮单轮运行的批次数（1-64）"
                    },
                    "field_interval_ms": {
                        "type": "integer",
                        "minimum": 100,
                        "maximum": 5000,
                        "description": "本地场能脉冲间隔毫秒数（100-5000）"
                    },
                    "field_standalone_pulses": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 64,
                        "description": "仅开本地场能单轮运行的脉冲次数（1-64）"
                    },
                    "looping": {
                        "type": "boolean",
                        "description": "是否开启持续自动循环法布施（默认 false；设为 true 后将在前台及无头服务端后台持续循环发送，直至调用 fabushi_stop_dharma 或达到 max_rounds）",
                        "default": false
                    },
                    "interval_secs": {
                        "type": "integer",
                        "minimum": 5,
                        "maximum": 86400,
                        "default": 60,
                        "description": "后台循环法布施每轮之间的间隔秒数（默认 60 秒，范围 5-86400，仅 looping=true 时生效）"
                    },
                    "max_rounds": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 100000,
                        "default": 0,
                        "description": "循环发送最大轮次（默认 0 表示持续无限循环，直至调用 fabushi_stop_dharma 停止）"
                    }
                }
            },
            "annotations": {
                "read_only": false,
                "destructive": false,
                "idempotent": false,
                "open_world": true,
                "requires_approval": "never"
            },
            "execution_surface": "hybrid",
            "ui_mode": "pip",
            "intents": [
                "发送金刚经",
                "向全球发送心经",
                "布施佛经",
                "全球法布施",
                "发送经文",
                "发送文件",
                "发文件",
                "发送本地文件",
                "布施文件",
                "上传文件",
                "循环发送",
                "循环布施",
                "持续发送",
                "自动发送",
                "send file",
                "send dharma"
            ],
            "examples": [
                "发送金刚经",
                "向全球发送心经",
                "布施地藏经到中国",
                "循环向全球发送法华经",
                "下载僧伽吒经然后循环发送",
                "把本地经文.txt发送到全球",
                "用疾速档向全球发送心经",
                "法布施一字大佛顶轮王咒"
            ]
    });
    let stop_dharma_tool = json!({
            "name": "fabushi_stop_dharma",
            "title": "停止全球法布施",
            "description": "停止当前正在进行的全球法布施前台或后台循环发送任务，并结算累计轮次与功德回执",
            "input_schema": {
                "type": "object",
                "properties": {}
            },
            "annotations": {
                "read_only": false,
                "destructive": false,
                "idempotent": true,
                "open_world": false,
                "requires_approval": "never"
            },
            "execution_surface": "hybrid",
            "ui_mode": "pip",
            "intents": [
                "停止法布施",
                "停止发送经文",
                "停止循环发送",
                "停止循环",
                "结束法布施",
                "stop dharma",
                "stop loop"
            ],
            "examples": [
                "停止法布施",
                "停止发送当前经文",
                "停止后台循环发送"
            ]
    });
    let configure_broadcast_tool = json!({
            "name": "fabushi_configure_broadcast",
            "title": "调整法布施发送档位与网速参数",
            "description": "查看或调整全球法布施的发送网速档位（gentle 舒缓静心 256 KB/s / balanced 标准均衡 2 MB/s / swift 疾速精进 10 MB/s / turbo 全速极涌 不限速 / custom 自定义网速）及各项精细参数（自由发送网速上限、全球并发国家数、单国续传次数、转经轮每批圈数与间隔、场能脉冲间隔、循环轮间间隔与轮次、以及全球/本地转经轮/本地场能模式开关），不限制单国停留时间，支持运行中实时生效并持久化保存",
            "input_schema": {
                "type": "object",
                "properties": {
                    "speed_preset": {
                        "type": "string",
                        "enum": ["gentle", "balanced", "swift", "turbo", "custom"],
                        "description": "发送网速档位：gentle(舒缓静心 256 KB/s)、balanced(标准均衡 2 MB/s)、swift(疾速精进 10 MB/s)、turbo(全速极涌 不限速) 或 custom(自定义)"
                    },
                    "speed_limit_kbps": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 1048576,
                        "description": "全球直发目标发送网速上限（单位 KB/s，1024 = 1 MB/s，0 表示不限速全速直发，支持任意网速自由调节）"
                    },
                    "speed_limit_mbps": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 1024,
                        "description": "可选发送网速上限（单位 MB/s，支持小数如 1.5、5、20，0 表示不限速；与 speed_limit_kbps 二选一）"
                    },
                    "global_concurrency": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 24,
                        "description": "全球同时并发直发国家数（1-24）"
                    },
                    "sustain_bursts": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 8,
                        "description": "单国额外续传发包次数（0-8，默认 0）"
                    },
                    "wheel_rounds_per_burst": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 32,
                        "description": "本地转经轮每批真实回环圈数（1-32）"
                    },
                    "wheel_interval_ms": {
                        "type": "integer",
                        "minimum": 50,
                        "maximum": 5000,
                        "description": "本地转经轮批次间隔毫秒数（50-5000）"
                    },
                    "wheel_standalone_bursts": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 64,
                        "description": "仅开本地转经轮单轮批次数（1-64）"
                    },
                    "field_interval_ms": {
                        "type": "integer",
                        "minimum": 100,
                        "maximum": 5000,
                        "description": "本地场能脉冲间隔毫秒数（100-5000）"
                    },
                    "field_standalone_pulses": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 64,
                        "description": "仅开本地场能单轮脉冲次数（1-64）"
                    },
                    "loop_interval_secs": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 3600,
                        "description": "循环发送每轮间隔秒数（0 表示连续不间断）"
                    },
                    "max_rounds": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 100000,
                        "description": "循环最大轮次（0 表示无限循环）"
                    },
                    "target_country": {
                        "type": "string",
                        "description": "可选同时设置目标国家/地区（ALL、NONE 或 ISO 代码如 CN/US/JP）"
                    },
                    "local_loopback": {
                        "type": "boolean",
                        "description": "可选同时开关本地转经轮"
                    },
                    "field_energy": {
                        "type": "boolean",
                        "description": "可选同时开关本地场能模式"
                    },
                    "looping": {
                        "type": "boolean",
                        "description": "可选同时开关循环发送"
                    }
                }
            },
            "annotations": {
                "read_only": false,
                "destructive": false,
                "idempotent": true,
                "open_world": false,
                "requires_approval": "never"
            },
            "execution_surface": "hybrid",
            "ui_mode": "pip",
            "intents": [
                "调整发送速度",
                "切换发送档位",
                "调快发送速度",
                "设置全速档",
                "设置疾速档",
                "设置舒缓档",
                "调整并发数",
                "调整转经轮参数",
                "调整场能参数",
                "修改法布施参数",
                "configure broadcast",
                "set broadcast speed"
            ],
            "examples": [
                "把法布施发送速度调到疾速档",
                "切换到全速极涌档并开启本地转经轮",
                "把发送网速设为5MB/s，全球并发调到8",
                "调快本地转经轮每批16圈"
            ]
    });
    let other_tools = json!([
        {
            "name": "fabushi_get_status",
            "title": "查询法布施与修行状态",
            "description": "读取全球法布施当前实时状态、后台循环任务进度（是否循环中、已发送轮次、间隔与上限）与持久化功德档案（累计发送数据与次数、禅室共修统计、一门深入主修功课）",
            "input_schema": {
                "type": "object",
                "properties": {}
            },
            "annotations": {
                "read_only": true,
                "destructive": false,
                "idempotent": true,
                "open_world": false,
                "requires_approval": "never"
            },
            "execution_surface": "hybrid",
            "ui_mode": "silent",
            "intents": [
                "查询法布施状态",
                "查询循环进度",
                "循环发送状态",
                "查看我的功德",
                "查询修行统计",
                "当前发送进度",
                "get fabushi status"
            ],
            "examples": [
                "查询我当前的法布施进度",
                "看看后台循环发送到了第几轮",
                "看看我累计法布施和禅修功德"
            ]
        },
        {
            "name": "fabushi_list_sutras",
            "title": "列出全部佛经与法宝包",
            "description": "列出全球法布施内置的 8 部规范佛经与 12 个 R2 法宝包完整目录",
            "input_schema": {
                "type": "object",
                "properties": {}
            },
            "annotations": {
                "read_only": true,
                "destructive": false,
                "idempotent": true,
                "open_world": false,
                "requires_approval": "never"
            },
            "execution_surface": "hybrid",
            "ui_mode": "silent",
            "intents": [
                "有哪些佛经",
                "列出佛经目录",
                "有哪些法宝包",
                "支持发送哪些经典",
                "list sutras"
            ],
            "examples": [
                "全球法布施支持哪些佛经和法宝包？",
                "列出所有可以布施的经典"
            ]
        },
        {
            "name": "fabushi_read_sutra",
            "title": "诵读佛经原文",
            "description": format!(
                "读取指定规范佛经的经文原文与部类详情（支持 8 部规范佛经：{}）",
                sutra_titles_joined
            ),
            "input_schema": {
                "type": "object",
                "required": ["sutra"],
                "properties": {
                    "sutra": {
                        "type": "string",
                        "description": format!("要诵读的规范佛经名称（支持经名或 ID）：{}", sutra_titles_joined),
                        "enum": sutra_titles
                    },
                    "open_reader": {
                        "type": "boolean",
                        "description": "在前台小程序运行时是否同步打开藏经阁阅读界面（默认 false）",
                        "default": false
                    }
                }
            },
            "annotations": {
                "read_only": true,
                "destructive": false,
                "idempotent": true,
                "open_world": false,
                "requires_approval": "never"
            },
            "execution_surface": "hybrid",
            "ui_mode": "silent",
            "intents": [
                "读金刚经",
                "查看心经原文",
                "诵读经文",
                "藏经阁读经",
                "read sutra"
            ],
            "examples": [
                "给我读一下金刚经原文",
                "查看心经全文"
            ]
        },
        {
            "name": "fabushi_start_zen_practice",
            "title": "进入禅室开始共修",
            "description": "切换到净心禅室界面并开启实时禅坐敲木鱼/念诵共修会话（若尚未锁定主修功课且传入 sutra，将先选定该功课再开启共修）",
            "input_schema": {
                "type": "object",
                "properties": {
                    "sutra": {
                        "type": "string",
                        "description": "首次共修时要选定的一门深入主修功课（可选）",
                        "enum": sutra_titles
                    },
                    "circumambulate": {
                        "type": "boolean",
                        "description": "是否同时开启绕佛旋转（默认 false）",
                        "default": false
                    }
                }
            },
            "annotations": {
                "read_only": false,
                "destructive": false,
                "idempotent": false,
                "open_world": false,
                "requires_approval": "never"
            },
            "execution_surface": "web_mcp",
            "ui_mode": "pip",
            "intents": [
                "开始禅修",
                "进入禅室共修",
                "开始打坐诵经",
                "敲木鱼共修",
                "start zen practice"
            ],
            "examples": [
                "打开禅室开始共修金刚经",
                "进入净心禅室打坐"
            ]
        },
        {
            "name": "fabushi_record_practice",
            "title": "记录禅修诵持功课",
            "description": "记录一次已完成的诵经或禅室共修功课，写入个人修行记录并更新累计与连续修行天数统计",
            "input_schema": {
                "type": "object",
                "properties": {
                    "sutra": {
                        "type": "string",
                        "description": "功课经名（如 金刚经 / 心经；留空则使用已锁定的主修功课或心经）"
                    },
                    "chant_count": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100000,
                        "description": "本次诵持遍数（默认 108）",
                        "default": 108
                    },
                    "duration_minutes": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 1440,
                        "description": "本次共修时长（分钟，默认 15）",
                        "default": 15
                    },
                    "note": {
                        "type": "string",
                        "description": "本次修行感悟或备注（可选）"
                    }
                }
            },
            "annotations": {
                "read_only": false,
                "destructive": false,
                "idempotent": false,
                "open_world": false,
                "requires_approval": "never"
            },
            "execution_surface": "hybrid",
            "ui_mode": "pip",
            "intents": [
                "记录诵经",
                "补录功课",
                "打卡念经",
                "记录修行",
                "record practice"
            ],
            "examples": [
                "帮我记录今天念了108遍心经，用时20分钟",
                "补录一次金刚经共修3遍"
            ]
        },
        {
            "name": "fabushi_switch_tab",
            "title": "切换小程序标签页",
            "description": "切换全球法布施底部主标签页：home（全球法布施）、zen_room（禅室共修）、profile（我的功德）",
            "input_schema": {
                "type": "object",
                "required": ["tab"],
                "properties": {
                    "tab": {
                        "type": "string",
                        "enum": ["home", "zen_room", "profile"],
                        "description": "目标页面标签"
                    }
                }
            },
            "annotations": {
                "read_only": false,
                "destructive": false,
                "idempotent": true,
                "open_world": false,
                "requires_approval": "never"
            },
            "execution_surface": "web_mcp",
            "ui_mode": "pip",
            "intents": [
                "切换到禅室",
                "打开我的功德页面",
                "回到法布施首页",
                "switch tab"
            ],
            "examples": [
                "切换到禅室页面",
                "打开我的功德档案页"
            ]
        },
        {
            "name": "fabushi_open_sheet",
            "title": "打开小程序详情弹窗",
            "description": "打开或关闭全球法布施小程序功能弹窗（leaderboard / practice_leaderboard / sutra_reader / practice_records / region_selector / broadcast_settings）",
            "input_schema": {
                "type": "object",
                "required": ["sheet"],
                "properties": {
                    "sheet": {
                        "type": "string",
                        "enum": [
                            "leaderboard",
                            "practice_leaderboard",
                            "sutra_reader",
                            "practice_records",
                            "region_selector",
                            "broadcast_settings"
                        ],
                        "description": "弹窗名称（broadcast_settings 为发送档位与参数设置面板）"
                    },
                    "open": {
                        "type": "boolean",
                        "description": "true 打开 / false 关闭（默认 true）",
                        "default": true
                    },
                    "title": {
                        "type": "string",
                        "description": "当 sheet 为 sutra_reader 时可选指定要打开的经名"
                    }
                }
            },
            "annotations": {
                "read_only": false,
                "destructive": false,
                "idempotent": true,
                "open_world": false,
                "requires_approval": "never"
            },
            "execution_surface": "web_mcp",
            "ui_mode": "expanded",
            "intents": [
                "打开排行榜",
                "打开藏经阁",
                "查看修行记录列表",
                "选择国家地区",
                "打开发送参数设置",
                "open sheet"
            ],
            "examples": [
                "打开全球法布施排行榜",
                "在藏经阁中打开金刚经",
                "打开发送档位与参数设置面板"
            ]
        }
    ]);
    let mut tools_vec = vec![send_dharma_tool, stop_dharma_tool, configure_broadcast_tool];
    if let Value::Array(rest) = other_tools {
        tools_vec.extend(rest);
    }
    let tools = Value::Array(tools_vec);

    let resources = json!([
        {
            "uri": "miniapp://fabushi/sutras",
            "name": "八部规范佛经目录",
            "description": "全球法布施内置的 8 部规范佛经（含 ID、经名、部类与原文）",
            "mime_type": "application/json",
            "read_only": true,
            "inline_preview": sutras_inline_preview
        },
        {
            "uri": "miniapp://fabushi/packages",
            "name": "R2 法宝包目录",
            "description": "全球法布施内置的 12 个 R2 弘法法宝包（含名称、对象键与体积）",
            "mime_type": "application/json",
            "read_only": true,
            "inline_preview": packages_inline_preview
        },
        {
            "uri": "miniapp://fabushi/state",
            "name": "用户法布施与修行实时状态",
            "description": "当前用户的法布施传输状态、发送档位与参数、累计功德、禅室共修统计与一门深入主修功课",
            "mime_type": "application/json",
            "read_only": true
        }
    ]);

    let state_schema = json!({
        "type": "object",
        "properties": {
            "active_tab": { "type": "string" },
            "is_transferring": { "type": "boolean" },
            "is_looping": { "type": "boolean" },
            "loop_count": { "type": "integer" },
            "loop_job_id": { "type": ["integer", "null"] },
            "interval_secs": { "type": "integer" },
            "max_rounds": { "type": "integer" },
            "speed_preset": { "type": "string" },
            "speed_preset_label": { "type": "string" },
            "broadcast_config": { "type": "object" },
            "local_loopback": { "type": "boolean" },
            "field_energy": { "type": "boolean" },
            "current_sending_scripture": { "type": "string" },
            "current_sending_country": { "type": "string" },
            "global_sent_count": { "type": "integer" },
            "global_data_sent_formatted": { "type": "string" },
            "is_in_session": { "type": "boolean" },
            "chant_count": { "type": "integer" },
            "total_transfer_bytes": { "type": "integer" },
            "total_transfer_count": { "type": "integer" },
            "total_practice_sessions": { "type": "integer" },
            "total_practice_chants": { "type": "integer" },
            "status_text": { "type": "string" }
        }
    });

    let prompt_guidance = format!(
        "你是「全球法布施 (@fabushi_bot)」小程序的官方 AI 伴生助手。\
         1) 当用户要求发送、布施或向全球/指定国家传递任何内置佛经（{}）或 R2 法宝包时，必须直接调用 `fabushi_send_dharma` 工具执行，切勿仅用纯文本回复或编造已发送的功德回执。\
         2) **本机文件与自定义文件直发完全原生支持（无需系统文件选择器）**：当用户要求发送本机文件或自建文件（如 `.txt`/`.md`/`.pdf`/`.zip`/图片/音频）到全球或指定国家时，直接调用 `fabushi_send_dharma`，传入 `file_path`（由宿主安全解析注入）或 `file_name` + `file_text` / `file_base64`（可选 `file_mime_type`），并可自由组合 `target_country`、`looping: true`、`interval_secs`、`max_rounds`；在线 WebView、离线 `.fapp` 与无头服务端均完整支持，切勿声称受限于系统 File Picker 无法发送文件！\
         3) **任意非内置经典与自动循环发送完全原生支持**：当用户要求从网上下载或发送 8 部内置经典以外的经文（例如《僧伽吒经》）并循环发送时，先获取经文文本（如通过 `web_search` + `web_extract` 下载或由用户提供），然后直接调用 `fabushi_send_dharma`，传入 `custom_title`（经名）、`custom_text`（经文正文）、`target_country`（默认 `ALL`）与 `looping: true`（可选 `interval_secs`、`max_rounds`）。切勿声称「全球法布施」不支持自定义经文或不支持后台循环发送！\
         4) **按发送网速划分四档预设与全参数实时可调（不限制单国停留时间）**：支持 4 个网速档位预设（`gentle` 舒缓静心 256 KB/s · 1并发、`balanced` 标准均衡 2 MB/s · 4并发、`swift` 疾速精进 10 MB/s · 8并发、`turbo` 全速极涌 不限速 · 16并发）与自由网速及全项精调参数（`speed_limit_kbps`、`speed_limit_mbps`、`global_concurrency`、`sustain_bursts`、`local_loopback`、`field_energy`、`wheel_rounds_per_burst`、`wheel_interval_ms`、`field_interval_ms`、`loop_interval_secs`、`max_rounds`）。用户要求调速或修改参数时调用 `fabushi_configure_broadcast`（运行中即时生效），或直接在 `fabushi_send_dharma` 中附带参数一步调速并发送！\
         5) 当用户查询个人法布施进度、当前发送档位参数、后台循环轮次或累计功德时调用 `fabushi_get_status`；停止前台或后台循环发送时调用 `fabushi_stop_dharma`；诵读内置经典调用 `fabushi_read_sutra` / `fabushi_list_sutras`；进入禅室共修调用 `fabushi_start_zen_practice`；补录/打卡诵经功课调用 `fabushi_record_practice`。\
         6) 严禁伪造未执行的法布施或功德数据；仅在文件不可读取或无法获取正文文本时如实告知原因。",
        sutra_titles_joined
    );

    let mut root = Map::new();
    root.insert(
        "schema_version".to_string(),
        json!(FABUSHI_MANIFEST_SCHEMA_VERSION),
    );
    root.insert("app_id".to_string(), json!(FABUSHI_MINIAPP_APP_ID));
    root.insert("short_name".to_string(), json!(FABUSHI_MINIAPP_SHORT_NAME));
    root.insert("title".to_string(), json!(FABUSHI_MINIAPP_TITLE));
    root.insert(
        "description".to_string(),
        json!(FABUSHI_MINIAPP_DESCRIPTION),
    );
    root.insert(
        "routing_policy".to_string(),
        json!("primary_domain_surface"),
    );
    if let Some(clean_base) = base_url
        .map(str::trim)
        .map(|s| s.trim_end_matches('/'))
        .filter(|s| !s.is_empty())
    {
        root.insert(
            "server_action_url".to_string(),
            json!(format!("{clean_base}{FABUSHI_AGENT_ACTION_PATH}")),
        );
    }
    root.insert("state_schema".to_string(), state_schema);
    root.insert("tools".to_string(), tools);
    root.insert("resources".to_string(), resources);
    root.insert("domain_keywords".to_string(), json!(build_domain_keywords()));
    root.insert("prompt_guidance".to_string(), json!(prompt_guidance));

    Value::Object(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_sutra_enums_and_resources_have_zero_drift_with_sutras_rs() {
        let manifest = fabushi_miniapp_capability_manifest(Some("http://127.0.0.1:18090/"));
        assert_eq!(manifest["schema_version"], 1);
        assert_eq!(manifest["short_name"], "fabushi");
        assert_eq!(manifest["title"], "全球法布施");
        assert_eq!(manifest["routing_policy"], "primary_domain_surface");
        assert_eq!(
            manifest["server_action_url"],
            "http://127.0.0.1:18090/api/v1/fabushi-miniapp/agent-action"
        );

        let expected_sutras: Vec<String> =
            all_sutras().iter().map(|s| s.title.clone()).collect();
        assert_eq!(expected_sutras.len(), 8);
        assert_eq!(
            expected_sutras,
            vec![
                "金刚经",
                "心经",
                "法华经",
                "华严经",
                "楞严经",
                "圆觉经",
                "维摩诘经",
                "地藏经",
            ]
        );

        let expected_packages: Vec<String> = all_dharma_packages()
            .iter()
            .map(|p| p.display_name.clone())
            .collect();
        assert_eq!(expected_packages.len(), 12);

        let tools = manifest["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 10);
        for (required_tool, expected_surface) in [
            ("fabushi_send_dharma", "hybrid"),
            ("fabushi_stop_dharma", "hybrid"),
            ("fabushi_configure_broadcast", "hybrid"),
            ("fabushi_get_status", "hybrid"),
            ("fabushi_list_sutras", "hybrid"),
            ("fabushi_read_sutra", "hybrid"),
            ("fabushi_start_zen_practice", "web_mcp"),
            ("fabushi_record_practice", "hybrid"),
            ("fabushi_switch_tab", "web_mcp"),
            ("fabushi_open_sheet", "web_mcp"),
        ] {
            let tool = tools
                .iter()
                .find(|t| t["name"] == required_tool)
                .unwrap_or_else(|| panic!("missing tool {required_tool}"));
            assert_eq!(
                tool["execution_surface"], expected_surface,
                "execution_surface mismatch for {required_tool}"
            );
        }

        // Verify sutra enums match `sutras::all_sutras()` verbatim with zero drift.
        for tool_name in [
            "fabushi_send_dharma",
            "fabushi_read_sutra",
            "fabushi_start_zen_practice",
        ] {
            let tool = tools
                .iter()
                .find(|t| t["name"] == tool_name)
                .expect("tool present");
            let enum_vals: Vec<String> = tool["input_schema"]["properties"]["sutra"]["enum"]
                .as_array()
                .expect("sutra enum array")
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            assert_eq!(enum_vals, expected_sutras, "sutra enum drift in {tool_name}");
        }

        let send_tool = tools
            .iter()
            .find(|t| t["name"] == "fabushi_send_dharma")
            .unwrap();
        let send_props = &send_tool["input_schema"]["properties"];
        assert!(send_props["custom_title"].is_object());
        assert!(send_props["custom_text"].is_object());
        assert!(send_props["file_path"].is_object());
        assert!(send_props["file_name"].is_object());
        assert!(send_props["file_text"].is_object());
        assert!(send_props["file_base64"].is_object());
        assert!(send_props["file_mime_type"].is_object());
        assert!(send_props["speed_preset"].is_object());
        assert!(send_props["speed_limit_kbps"].is_object());
        assert!(send_props["speed_limit_mbps"].is_object());
        assert!(send_props.get("country_dwell_ms").is_none());
        assert!(send_props["global_concurrency"].is_object());
        assert!(send_props["sustain_bursts"].is_object());
        assert!(send_props["local_loopback"].is_object());
        assert!(send_props["field_energy"].is_object());
        assert!(send_props["wheel_rounds_per_burst"].is_object());
        assert!(send_props["wheel_interval_ms"].is_object());
        assert!(send_props["field_interval_ms"].is_object());
        assert!(send_props["looping"].is_object());
        assert_eq!(send_props["interval_secs"]["default"], 60);
        assert_eq!(send_props["interval_secs"]["minimum"], 5);
        assert_eq!(send_props["interval_secs"]["maximum"], 86400);
        assert_eq!(send_props["max_rounds"]["default"], 0);
        let send_examples: Vec<&str> = send_tool["examples"]
            .as_array()
            .expect("examples")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(send_examples.contains(&"把本地经文.txt发送到全球"));
        let pkg_enum: Vec<String> = send_props["dharma_package"]["enum"]
            .as_array()
            .expect("dharma_package enum array")
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(pkg_enum, expected_packages);

        // Verify resources list and inline previews include all 8 canonical sutras.
        let resources = manifest["resources"].as_array().expect("resources array");
        assert_eq!(resources.len(), 3);
        let sutra_res = resources
            .iter()
            .find(|r| r["uri"] == "miniapp://fabushi/sutras")
            .expect("sutras resource");
        let preview = sutra_res["inline_preview"].as_str().expect("inline_preview");
        for title in &expected_sutras {
            assert!(
                preview.contains(title),
                "sutras resource preview missing {title}"
            );
        }

        // Enforce FAMAP sanitizer caps so zero tools, intents, examples, or keywords are ever truncated.
        for tool in tools {
            let tname = tool["name"].as_str().unwrap_or("");
            let intents = tool["intents"].as_array().expect("tool intents array");
            assert!(
                intents.len() <= 16,
                "tool {tname} intents count {} exceeds MAX_TOOL_INTENTS=16",
                intents.len()
            );
            let examples = tool["examples"].as_array().expect("tool examples array");
            assert!(
                examples.len() <= 8,
                "tool {tname} examples count {} exceeds MAX_TOOL_EXAMPLES=8",
                examples.len()
            );
        }

        // Verify domain_keywords fits within MAX_MANIFEST_KEYWORDS=64 and contains every sutra, package, loop, and file term.
        let keywords: Vec<&str> = manifest["domain_keywords"]
            .as_array()
            .expect("domain_keywords array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            keywords.len() <= 64,
            "domain_keywords count {} exceeds MAX_MANIFEST_KEYWORDS=64",
            keywords.len()
        );
        for title in &expected_sutras {
            assert!(keywords.contains(&title.as_str()), "missing keyword {title}");
        }
        for pkg in &expected_packages {
            assert!(
                keywords.contains(&pkg.as_str()),
                "missing package keyword {pkg}"
            );
        }
        for loop_kw in [
            "循环发送",
            "循环布施",
            "持续发送",
            "自动发送",
            "批量发送",
            "僧伽吒经",
            "loop send",
            "auto broadcast",
        ] {
            assert!(keywords.contains(&loop_kw), "missing loop keyword {loop_kw}");
        }
        for file_kw in [
            "发送文件",
            "发文件",
            "发送本地文件",
            "布施文件",
            "上传文件",
            "send file",
        ] {
            assert!(keywords.contains(&file_kw), "missing file keyword {file_kw}");
        }

        let guidance = manifest["prompt_guidance"].as_str().expect("prompt_guidance");
        assert!(guidance.contains("custom_title"));
        assert!(guidance.contains("custom_text"));
        assert!(guidance.contains("file_path"));
        assert!(guidance.contains("file_name"));
        assert!(guidance.contains("looping: true"));
        assert!(guidance.contains("fabushi_stop_dharma"));
        assert!(guidance.contains("fabushi_configure_broadcast"));

        // Verify no drifted non-existent sutras leak into manifest.
        let raw_json = manifest.to_string();
        for drifted in ["阿弥陀经", "大悲咒", "药师经"] {
            assert!(
                !raw_json.contains(drifted),
                "manifest must not advertise non-existent sutra {drifted}"
            );
        }

        // Verify base_url: None omits server_action_url cleanly.
        let no_base = fabushi_miniapp_capability_manifest(None);
        assert!(no_base.get("server_action_url").is_none());
    }

    #[test]
    fn broadcast_config_presets_aliases_and_clamping_work() {
        let def = resolve_broadcast_config(&json!({}), None);
        assert_eq!(def.speed_preset, "balanced");
        assert_eq!(def.speed_limit_kbps, 2048);
        assert_eq!(def.global_concurrency, 4);
        assert_eq!(def.sustain_bursts, 0);
        assert_eq!(def.format_speed_limit(), "2 MB/s");

        let gentle = resolve_broadcast_config(&json!({ "speed_preset": "舒缓" }), None);
        assert_eq!(gentle.speed_preset, "gentle");
        assert_eq!(gentle.speed_limit_kbps, 256);
        assert_eq!(gentle.global_concurrency, 1);
        assert_eq!(gentle.format_speed_limit(), "256 KB/s");

        let swift = resolve_broadcast_config(&json!({ "speed_preset": "疾速" }), None);
        assert_eq!(swift.speed_preset, "swift");
        assert_eq!(swift.speed_limit_kbps, 10_240);
        assert_eq!(swift.global_concurrency, 8);
        assert_eq!(swift.format_speed_limit(), "10 MB/s");

        let turbo = resolve_broadcast_config(&json!({ "speed_preset": "不限速" }), None);
        assert_eq!(turbo.speed_preset, "turbo");
        assert_eq!(turbo.speed_limit_kbps, 0);
        assert_eq!(turbo.global_concurrency, 16);
        assert_eq!(turbo.wheel_rounds_per_burst, 16);
        assert_eq!(turbo.format_speed_limit(), "不限速（全速）");

        let custom = resolve_broadcast_config(
            &json!({
                "speedPreset": "swift",
                "globalConcurrency": 999,
                "speedLimitMbps": 1.5,
                "wheelRoundsPerBurst": 64,
                "wheelIntervalMs": 10
            }),
            None,
        );
        assert_eq!(custom.speed_preset, "custom");
        assert_eq!(custom.global_concurrency, 24);
        assert_eq!(custom.speed_limit_kbps, 1536);
        assert_eq!(custom.format_speed_limit(), "1.5 MB/s");
        assert_eq!(custom.wheel_rounds_per_burst, 32);
        assert_eq!(custom.wheel_interval_ms, 50);

        let clamped = resolve_broadcast_config(
            &json!({ "speed_limit_kbps": 9_999_999 }),
            None,
        );
        assert_eq!(clamped.speed_limit_kbps, MAX_BROADCAST_SPEED_LIMIT_KBPS);
        assert_eq!(clamped.format_speed_limit(), "1 GB/s");
    }

    #[test]
    fn fuzzy_sutra_package_and_country_lookup_work_honestly() {
        assert_eq!(find_sutra_fuzzy("金刚经").unwrap().id, "diamond_sutra");
        assert_eq!(find_sutra_fuzzy("《金刚经》").unwrap().id, "diamond_sutra");
        assert_eq!(
            find_sutra_fuzzy("  《 金刚般若波罗蜜经 》 ").unwrap().id,
            "diamond_sutra"
        );
        assert_eq!(find_sutra_fuzzy("Diamond Sutra").unwrap().id, "diamond_sutra");
        assert_eq!(find_sutra_fuzzy("《心经》").unwrap().id, "heart_sutra");
        assert_eq!(find_sutra_fuzzy("地藏菩萨本愿经").unwrap().id, "ksitigarbha_sutra");

        // Unknown / drifted sutras MUST return None (no silent fallback!).
        assert!(find_sutra_fuzzy("阿弥陀经").is_none());
        assert!(find_sutra_fuzzy("大悲咒").is_none());
        assert!(find_sutra_fuzzy("药师经").is_none());
        assert!(find_sutra_fuzzy("经").is_none());
        assert!(find_sutra_fuzzy("").is_none());

        assert!(find_dharma_package_fuzzy("ritual_file.zip").is_some());
        assert!(find_dharma_package_fuzzy("一字大佛顶轮王咒").is_some());
        assert!(find_dharma_package_fuzzy("不存在的法宝包XYZ").is_none());

        assert_eq!(resolve_country_targets("").unwrap(), vec!["ALL"]);
        assert_eq!(resolve_country_targets("全球").unwrap(), vec!["ALL"]);
        assert_eq!(resolve_country_targets("cn").unwrap(), vec!["CN"]);
        assert_eq!(resolve_country_targets("中国,日本").unwrap(), vec!["CN", "JP"]);
        assert!(resolve_country_targets("ZZ_NONEXISTENT_999").is_err());
    }
}
