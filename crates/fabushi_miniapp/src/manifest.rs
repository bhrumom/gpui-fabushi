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

        let matched_code = if let Some(c) = country_by_code(&upper) {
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

fn push_unique(out: &mut Vec<String>, item: impl Into<String>) {
    let val = item.into();
    let trimmed = val.trim();
    if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
        out.push(trimmed.to_string());
    }
}

fn build_domain_keywords() -> Vec<String> {
    let mut keywords = Vec::new();
    for base in [
        "全球法布施",
        "法布施",
        "布施",
        "佛经",
        "经文",
        "诵经",
        "读经",
        "弘法",
        "普渡",
        "禅室",
        "禅修",
        "共修",
        "木鱼",
        "功德",
        "法宝",
        "法宝包",
        "一门深入",
        "藏经阁",
        "修行记录",
        "转经轮",
        "dharma",
        "sutra",
        "fabushi",
        "zen",
    ] {
        push_unique(&mut keywords, base);
    }

    for sutra in all_sutras() {
        push_unique(&mut keywords, &sutra.title);
        push_unique(&mut keywords, format!("《{}》", sutra.title));
        push_unique(&mut keywords, &sutra.id);
        push_unique(&mut keywords, &sutra.category);
        for &alias in sutra_aliases(&sutra.id) {
            push_unique(&mut keywords, alias);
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

    let tools = json!([
        {
            "name": "fabushi_send_dharma",
            "title": "发起全球法布施",
            "description": format!(
                "向全球 249+ 国家/地区节点或指定国家发送佛经法布施（支持 8 部规范佛经：{}，以及 12 个 R2 法宝包或自定义经文/链接）。在前台 WebView 打开时会驱动地球光束动画，无前台时可通过服务端直接记录功德并发送回执。",
                sutra_titles_joined
            ),
            "input_schema": {
                "type": "object",
                "properties": {
                    "sutra": {
                        "type": "string",
                        "description": format!("要布施的规范佛经名称（与 dharma_package / custom_text 三选一，默认 心经）。可选：{}", sutra_titles_joined),
                        "enum": sutra_titles
                    },
                    "dharma_package": {
                        "type": "string",
                        "description": "要布施的 12 种 R2 法宝包名称或对象键（可选）",
                        "enum": package_names
                    },
                    "custom_text": {
                        "type": "string",
                        "description": "自定义法布施经文、佛号、回向文字或法宝链接（可选）"
                    },
                    "target_country": {
                        "type": "string",
                        "description": "目标国家/地区 ISO 两位代码或中文名，ALL 代表全球 249+ 节点（默认 ALL，如 CN / US / JP / SG）",
                        "default": "ALL"
                    },
                    "looping": {
                        "type": "boolean",
                        "description": "是否开启循环持续法布施（默认 false）",
                        "default": false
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
                "弘法传递",
                "发经",
                "法布施",
                "send sutra",
                "send dharma"
            ],
            "examples": [
                "发送金刚经",
                "向全球发送心经",
                "布施地藏经到中国",
                "循环向全球发送法华经",
                "法布施一字大佛顶轮王咒"
            ]
        },
        {
            "name": "fabushi_stop_dharma",
            "title": "停止全球法布施",
            "description": "停止当前正在进行的全球法布施传输并结算本次功德回执",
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
                "结束法布施",
                "stop dharma"
            ],
            "examples": [
                "停止法布施",
                "停止发送当前经文"
            ]
        },
        {
            "name": "fabushi_get_status",
            "title": "查询法布施与修行状态",
            "description": "读取全球法布施当前实时状态与持久化功德档案（正在发送的经文与地区、累计发送数据与次数、禅室共修统计、一门深入主修功课）",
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
                "查看我的功德",
                "查询修行统计",
                "当前发送进度",
                "get fabushi status"
            ],
            "examples": [
                "查询我当前的法布施进度",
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
            "description": "打开或关闭全球法布施小程序功能弹窗（leaderboard / practice_leaderboard / sutra_reader / practice_records / region_selector）",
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
                            "region_selector"
                        ],
                        "description": "弹窗名称"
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
                "open sheet"
            ],
            "examples": [
                "打开全球法布施排行榜",
                "在藏经阁中打开金刚经"
            ]
        }
    ]);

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
            "description": "当前用户的法布施传输状态、累计功德、禅室共修统计与一门深入主修功课",
            "mime_type": "application/json",
            "read_only": true
        }
    ]);

    let state_schema = json!({
        "type": "object",
        "properties": {
            "active_tab": { "type": "string" },
            "is_transferring": { "type": "boolean" },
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
         1) 当用户要求发送、布施或向全球/指定国家传递任何佛经（如《金刚经》、《心经》等内置八部经典：{}）、R2 法宝包或自定义经文时，必须直接调用 `fabushi_send_dharma` 工具执行，切勿仅用纯文本回复或编造已发送的功德回执。\
         2) 当用户要求阅读或查看经文原文时，直接调用 `fabushi_read_sutra`；询问支持哪些经典或法宝包时，调用 `fabushi_list_sutras`。\
         3) 当用户查询个人法布施进度/累计功德时调用 `fabushi_get_status`；要求进入禅室共修时调用 `fabushi_start_zen_practice`；要求补录/打卡诵经功课时调用 `fabushi_record_practice`。\
         4) 严禁伪造未执行的法布施或功德数据；若用户指定的经典不在 8 部内置规范经典中，应如实告知工具返回的可用经典列表，并询问是否改用 `custom_text` 发送。",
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
        assert_eq!(tools.len(), 9);
        for required_tool in [
            "fabushi_send_dharma",
            "fabushi_stop_dharma",
            "fabushi_get_status",
            "fabushi_list_sutras",
            "fabushi_read_sutra",
            "fabushi_start_zen_practice",
            "fabushi_record_practice",
            "fabushi_switch_tab",
            "fabushi_open_sheet",
        ] {
            assert!(
                tools.iter().any(|t| t["name"] == required_tool),
                "missing tool {required_tool}"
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
        let pkg_enum: Vec<String> = send_tool["input_schema"]["properties"]["dharma_package"]["enum"]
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

        // Verify domain_keywords contains every sutra title, alias, and package display_name.
        let keywords: Vec<&str> = manifest["domain_keywords"]
            .as_array()
            .expect("domain_keywords array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for title in &expected_sutras {
            assert!(keywords.contains(&title.as_str()), "missing keyword {title}");
        }
        for pkg in &expected_packages {
            assert!(
                keywords.contains(&pkg.as_str()),
                "missing package keyword {pkg}"
            );
        }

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
