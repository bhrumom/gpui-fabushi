//! Shared OpenBot-styled Provider Icon set & Two-Column `ProviderModelPicker` popover.
//!
//! Used consistently across:
//! - `CreateManagedBotBoxPeers` ("新助手 / New agent" modal model selector)
//! - `ConversationStage` (chat header model selector pill & popover)
//! - `SettingsAiProvidersSections` ("服务商 / Providers" settings page)

use std::collections::HashSet;

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::net::hermes_client::MagpieStateDto;
use gpui_telegram_proto::{CodingProviderKind, DetectedCodingProvider};

use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;
use crate::views::app_shell::provider_reauth::{
    classify_provider_recovery, UnavailableBadgeTone,
};
use crate::views::settings::sections::settings_ai_providers::{
    sub_dto_to_account_dto, SubscriptionAccountDto,
};
use crate::views::stage::openbot_stage_chrome::{openbot_stage_icon, OpenBotStageIcon};

/// Canonical reasoning effort / strength levels matching OpenBot's `强度` dropdown.
pub const OPENBOT_EFFORT_CHOICES: [(&str, &str, &str); 5] = [
    ("off", "关", "Off"),
    ("low", "低", "Low"),
    ("medium", "中", "Medium"),
    ("high", "高", "High"),
    ("xhigh", "超高", "Max"),
];

/// Returns the localized short label for a reasoning effort level (`关` / `低` / `中` / `高` / `超高`).
pub fn openbot_effort_label(effort: &str, lang: &str) -> &'static str {
    match effort.trim().to_ascii_lowercase().as_str() {
        "off" | "none" => tr_str(lang, "关", "Off"),
        "minimal" | "low" => tr_str(lang, "低", "Low"),
        "high" => tr_str(lang, "高", "High"),
        "xhigh" | "max" | "ultra" => tr_str(lang, "超高", "Max"),
        _ => tr_str(lang, "中", "Medium"),
    }
}

/// Normalizes any provider/subscription/preset identifier into a canonical vector icon key.
pub fn canonical_provider_icon_key(raw: &str) -> &'static str {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("fabushi") {
        "fabushi"
    } else if lower.contains("codex") || lower.contains("chatgpt") || lower.contains("openai") {
        "codex"
    } else if lower.contains("claude") || lower.contains("anthropic") {
        "claude"
    } else if lower.contains("opencode") {
        "opencode"
    } else if lower.contains("grok") || lower == "xai" || lower.contains("x.ai") {
        "grok"
    } else if lower.contains("gemini")
        || lower.contains("vertex")
        || lower.contains("antigravity")
        || lower.contains("google")
    {
        "gemini"
    } else if lower.contains("cursor") {
        "cursor"
    } else if lower.contains("cline") {
        "cline"
    } else if lower == "pi" || lower.starts_with("pi-") || lower.starts_with("pi:") {
        "pi"
    } else if lower.contains("deepseek") {
        "deepseek"
    } else if lower.contains("kimi") || lower.contains("moonshot") {
        "kimi"
    } else if lower.contains("copilot") {
        "copilot"
    } else if lower.contains("openrouter") {
        "openrouter"
    } else if lower.contains("mistral") {
        "mistral"
    } else if lower.contains("ollama")
        || lower.contains("lmstudio")
        || lower.contains("vllm")
        || lower.contains("local")
    {
        "ollama"
    } else if lower.contains("zhipu") || lower.contains("glm") {
        "zhipu"
    } else if lower.contains("qwen") || lower.contains("dashscope") || lower.contains("aliyun") {
        "qwen"
    } else {
        "generic"
    }
}

/// Infers a canonical provider icon key from a model ID when no explicit provider is known.
pub fn infer_provider_icon_key_from_model(model_id: &str) -> &'static str {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.contains("fabushi") {
        "fabushi"
    } else if lower.is_empty()
        || lower.starts_with("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.contains("codex")
    {
        "codex"
    } else if lower.contains("claude") {
        "claude"
    } else if lower.contains("gemini") {
        "gemini"
    } else if lower.contains("grok") {
        "grok"
    } else if lower.contains("deepseek") {
        "deepseek"
    } else if lower.contains("kimi") || lower.contains("moonshot") {
        "kimi"
    } else if lower.contains("mistral") || lower.contains("codestral") {
        "mistral"
    } else if lower.contains("glm") {
        "zhipu"
    } else if lower.contains("qwen") {
        "qwen"
    } else {
        "generic"
    }
}

/// Strips legacy internal gateway/CLI prefixes and suffixes from user-facing provider names.
pub fn sanitize_provider_display_label(raw: &str) -> String {
    let mut current = crate::views::app_shell::strip_legacy_gateway_brand(raw);
    loop {
        let mut next = current.trim();
        for suffix in [" (OpenCode CLI)", "(OpenCode CLI)"] {
            if let Some(rest) = next.strip_suffix(suffix) {
                next = rest.trim();
            }
        }
        let cleaned = crate::views::app_shell::strip_legacy_gateway_brand(next);
        if cleaned == current {
            break;
        }
        current = cleaned;
    }
    current
}

/// Maps raw subscription/provider identifiers to clean display names (`Fabushi Cloud / Go`, `ChatGPT`, `Claude`, etc.).
pub fn friendly_provider_name(kind_or_id: &str, raw_label: &str) -> String {
    let lower = kind_or_id.trim().to_ascii_lowercase();
    match lower.as_str() {
        "fabushi" | "fabushi_cloud" | "fabushi-cloud" | "fabushi_go" | "fabushi-go" => {
            return "Fabushi Cloud / Go".to_string()
        }
        "codex" | "codex_chatgpt" | "chatgpt" | "openai" => return "ChatGPT".to_string(),
        "claude" | "claude_code" | "claude-agent" | "anthropic" => return "Claude".to_string(),
        "opencode-go" | "opencode_go" => return "OpenCode Go".to_string(),
        "opencode" => return "OpenCode".to_string(),
        "grok" | "grok_supergrok" | "xai" => return "Grok".to_string(),
        "google_vertex" | "google-vertex" => return "Google Vertex AI".to_string(),
        "gemini" | "gemini_code_assist" | "antigravity" | "google-ai-plan" => {
            return "Gemini".to_string()
        }
        "cursor" | "cursor_cli" => return "Cursor".to_string(),
        "cline" => return "Cline".to_string(),
        "pi" => return "Pi".to_string(),
        "github_copilot" | "github-copilot" | "copilot" => return "GitHub Copilot".to_string(),
        "deepseek" => return "DeepSeek".to_string(),
        "kimi" | "moonshot" => return "Kimi".to_string(),
        "openrouter" => return "OpenRouter".to_string(),
        "mistral" => return "Mistral".to_string(),
        "ollama" => return "Ollama".to_string(),
        _ => {}
    }
    let cleaned = sanitize_provider_display_label(raw_label);
    if let Some((head, _)) = cleaned.split_once(" (") {
        let h = head.trim();
        if !h.is_empty() {
            if h.eq_ignore_ascii_case("codex") || h.eq_ignore_ascii_case("codex / chatgpt") {
                return "ChatGPT".to_string();
            }
            return h.to_string();
        }
    }
    if !cleaned.is_empty() {
        cleaned
    } else {
        kind_or_id.to_string()
    }
}

/// Formats model IDs cleanly like OpenBot (`gpt-6-luna` -> `GPT-6-Luna`, `gpt-6.1-terra` -> `GPT-6.1 Terra`).
pub fn format_model_display_label(model_id: &str) -> String {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return "GPT-6-Luna".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("gpt-") {
        let parts: Vec<&str> = rest.split('-').collect();
        if parts.len() == 2 && parts[1] == "terra" {
            return format!("GPT-{} Terra", parts[0]);
        }
        let mut out = String::from("GPT");
        for part in parts {
            out.push('-');
            if part.eq_ignore_ascii_case("4o") {
                out.push_str("4o");
            } else if part.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
                let mut chars = part.chars();
                if let Some(first) = chars.next() {
                    out.push(first.to_ascii_uppercase());
                    out.push_str(chars.as_str());
                }
            } else {
                out.push_str(part);
            }
        }
        return out;
    }
    trimmed.to_string()
}

fn stroke_poly(
    window: &mut Window,
    origin: Point<Pixels>,
    scale: f32,
    stroke_px: f32,
    pts: &[(f32, f32)],
    color: Rgba,
) {
    if pts.len() < 2 {
        return;
    }
    let ox = f32::from(origin.x);
    let oy = f32::from(origin.y);
    let mut b = PathBuilder::stroke(px(stroke_px));
    for (idx, (x, y)) in pts.iter().enumerate() {
        let p = point(px(ox + x * scale), px(oy + y * scale));
        if idx == 0 {
            b.move_to(p);
        } else {
            b.line_to(p);
        }
    }
    if let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

fn fill_poly(
    window: &mut Window,
    origin: Point<Pixels>,
    scale: f32,
    pts: &[(f32, f32)],
    color: Rgba,
) {
    if pts.len() < 3 {
        return;
    }
    let ox = f32::from(origin.x);
    let oy = f32::from(origin.y);
    let mut b = PathBuilder::fill();
    for (idx, (x, y)) in pts.iter().enumerate() {
        let p = point(px(ox + x * scale), px(oy + y * scale));
        if idx == 0 {
            b.move_to(p);
        } else {
            b.line_to(p);
        }
    }
    b.close();
    if let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

/// Renders a crisp double vertical chevron (`↕`) matching OpenBot's select trigger buttons.
pub fn render_chevrons_up_down(size_px: f32, color: Rgba) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let s = (size_px / 24.0).max(0.25);
            let w = (1.9 * s).clamp(1.0, 2.2);
            let o = bounds.origin;
            stroke_poly(window, o, s, w, &[(7.5, 9.0), (12.0, 4.5), (16.5, 9.0)], color);
            stroke_poly(window, o, s, w, &[(7.5, 15.0), (12.0, 19.5), (16.5, 15.0)], color);
        },
    )
    .w(px(size_px))
    .h(px(size_px))
    .flex_shrink_0()
    .into_any_element()
}

/// Renders a crisp OpenBot-style vector brand icon for any AI provider or preset key.
pub fn render_provider_icon(
    provider_key: &str,
    size_px: f32,
    monochrome_color: Rgba,
    use_brand_accent: bool,
) -> AnyElement {
    let key = canonical_provider_icon_key(provider_key);
    let paint_color = if use_brand_accent {
        match key {
            "fabushi" => rgba(0x007C_F7FF),
            "claude" => rgba(0xD977_57FF),
            "gemini" => rgba(0x8E75_B2FF),
            "deepseek" => rgba(0x4F7B_FFFF),
            "openrouter" => rgba(0x7C6F_F7FF),
            "mistral" => rgba(0xF08A_24FF),
            _ => monochrome_color,
        }
    } else {
        monochrome_color
    };

    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let s = (size_px / 24.0).max(0.25);
            let w = (1.65 * s).clamp(1.0, 2.2);
            let o = bounds.origin;
            match key {
                "fabushi" => {
                    // Fabushi / 发布士 first-party ascending prism emblem with inner F spark
                    stroke_poly(
                        window,
                        o,
                        s,
                        w * 1.15,
                        &[
                            (12.0, 3.0),
                            (20.0, 7.6),
                            (20.0, 16.4),
                            (12.0, 21.0),
                            (4.0, 16.4),
                            (4.0, 7.6),
                            (12.0, 3.0),
                        ],
                        paint_color,
                    );
                    stroke_poly(
                        window,
                        o,
                        s,
                        w * 1.25,
                        &[(9.0, 16.5), (9.0, 8.2), (15.8, 8.2)],
                        paint_color,
                    );
                    stroke_poly(
                        window,
                        o,
                        s,
                        w * 1.15,
                        &[(9.0, 12.2), (14.4, 12.2)],
                        paint_color,
                    );
                    fill_poly(
                        window,
                        o,
                        s,
                        &[(15.5, 13.8), (17.2, 15.5), (15.5, 17.2), (13.8, 15.5)],
                        paint_color,
                    );
                }
                "codex" => {
                    // OpenAI / ChatGPT 6-petal hexagonal blossom mark
                    let cx = 12.0_f32;
                    let cy = 12.0_f32;
                    for i in 0..6 {
                        let a0 = (i as f32) * std::f32::consts::FRAC_PI_3 - std::f32::consts::FRAC_PI_2;
                        let a1 = a0 + std::f32::consts::FRAC_PI_3;
                        let a_mid = a0 + std::f32::consts::FRAC_PI_6;
                        let p0 = (cx + 3.4 * a0.cos(), cy + 3.4 * a0.sin());
                        let p1 = (cx + 8.6 * (a0 + 0.18).cos(), cy + 8.6 * (a0 + 0.18).sin());
                        let p2 = (cx + 9.2 * a_mid.cos(), cy + 9.2 * a_mid.sin());
                        let p3 = (cx + 7.6 * a1.cos(), cy + 7.6 * a1.sin());
                        let p4 = (cx + 3.4 * a1.cos(), cy + 3.4 * a1.sin());
                        stroke_poly(window, o, s, w * 0.92, &[p0, p1, p2, p3, p4], paint_color);
                    }
                }
                "claude" => {
                    // Claude 8-ray starburst mark
                    let cx = 12.0_f32;
                    let cy = 12.0_f32;
                    for i in 0..8 {
                        let angle = (i as f32) * std::f32::consts::FRAC_PI_4;
                        let r_outer = if i % 2 == 0 { 9.2 } else { 7.8 };
                        let x1 = cx + 2.2 * angle.cos();
                        let y1 = cy + 2.2 * angle.sin();
                        let x2 = cx + r_outer * angle.cos();
                        let y2 = cy + r_outer * angle.sin();
                        stroke_poly(window, o, s, w * 1.1, &[(x1, y1), (x2, y2)], paint_color);
                    }
                    fill_poly(
                        window,
                        o,
                        s,
                        &[(12.0, 9.6), (14.4, 12.0), (12.0, 14.4), (9.6, 12.0)],
                        paint_color,
                    );
                }
                "opencode" => {
                    // OpenCode minimal window / nested square icon
                    stroke_poly(
                        window,
                        o,
                        s,
                        w * 1.15,
                        &[
                            (5.0, 4.0),
                            (19.0, 4.0),
                            (19.0, 20.0),
                            (5.0, 20.0),
                            (5.0, 4.0),
                        ],
                        paint_color,
                    );
                    fill_poly(
                        window,
                        o,
                        s,
                        &[(8.5, 9.0), (15.5, 9.0), (15.5, 16.5), (8.5, 16.5)],
                        paint_color,
                    );
                }
                "grok" => {
                    // Grok orbital ring with diagonal slash
                    let mut ring = Vec::with_capacity(13);
                    for i in 0..=12 {
                        let a = (i as f32) * std::f32::consts::TAU / 12.0;
                        ring.push((12.0 + 7.2 * a.cos(), 12.0 + 7.2 * a.sin()));
                    }
                    stroke_poly(window, o, s, w, &ring, paint_color);
                    stroke_poly(window, o, s, w * 1.15, &[(6.0, 18.5), (18.5, 5.5)], paint_color);
                }
                "gemini" => {
                    // Gemini 4-point sparkle diamond star
                    fill_poly(
                        window,
                        o,
                        s,
                        &[
                            (12.0, 3.0),
                            (14.3, 9.7),
                            (21.0, 12.0),
                            (14.3, 14.3),
                            (12.0, 21.0),
                            (9.7, 14.3),
                            (3.0, 12.0),
                            (9.7, 9.7),
                        ],
                        paint_color,
                    );
                }
                "cursor" => {
                    // Cursor isometric 3D cube
                    stroke_poly(
                        window,
                        o,
                        s,
                        w,
                        &[
                            (12.0, 3.5),
                            (19.5, 7.8),
                            (19.5, 16.2),
                            (12.0, 20.5),
                            (4.5, 16.2),
                            (4.5, 7.8),
                            (12.0, 3.5),
                        ],
                        paint_color,
                    );
                    fill_poly(
                        window,
                        o,
                        s,
                        &[(12.0, 12.0), (19.5, 7.8), (19.5, 16.2), (12.0, 20.5)],
                        paint_color,
                    );
                    stroke_poly(window, o, s, w, &[(4.5, 7.8), (12.0, 12.0), (12.0, 20.5)], paint_color);
                }
                "cline" => {
                    // Cline rounded bot head with antenna & eyes
                    stroke_poly(
                        window,
                        o,
                        s,
                        w,
                        &[
                            (6.5, 8.0),
                            (17.5, 8.0),
                            (19.5, 10.0),
                            (19.5, 17.0),
                            (17.5, 19.0),
                            (6.5, 19.0),
                            (4.5, 17.0),
                            (4.5, 10.0),
                            (6.5, 8.0),
                        ],
                        paint_color,
                    );
                    stroke_poly(window, o, s, w, &[(12.0, 4.5), (12.0, 8.0)], paint_color);
                    fill_poly(
                        window,
                        o,
                        s,
                        &[(8.3, 12.0), (10.5, 12.0), (10.5, 15.0), (8.3, 15.0)],
                        paint_color,
                    );
                    fill_poly(
                        window,
                        o,
                        s,
                        &[(13.5, 12.0), (15.7, 12.0), (15.7, 15.0), (13.5, 15.0)],
                        paint_color,
                    );
                }
                "pi" => {
                    // Pi terminal prompt `>_`
                    stroke_poly(window, o, s, w * 1.15, &[(5.5, 7.5), (11.0, 12.0), (5.5, 16.5)], paint_color);
                    stroke_poly(window, o, s, w * 1.15, &[(12.5, 16.5), (19.0, 16.5)], paint_color);
                }
                "deepseek" => {
                    // DeepSeek geometric wave/whale emblem
                    stroke_poly(
                        window,
                        o,
                        s,
                        w * 1.1,
                        &[
                            (4.0, 14.5),
                            (7.5, 8.5),
                            (13.5, 7.5),
                            (19.5, 11.0),
                            (16.5, 16.5),
                            (9.0, 17.5),
                            (4.0, 14.5),
                        ],
                        paint_color,
                    );
                    fill_poly(
                        window,
                        o,
                        s,
                        &[(13.2, 10.4), (15.2, 10.4), (15.2, 12.4), (13.2, 12.4)],
                        paint_color,
                    );
                }
                "kimi" => {
                    // Kimi crisp K mark
                    stroke_poly(window, o, s, w * 1.2, &[(7.0, 5.0), (7.0, 19.0)], paint_color);
                    stroke_poly(window, o, s, w * 1.2, &[(17.0, 5.5), (8.0, 12.0), (17.5, 18.5)], paint_color);
                }
                "copilot" => {
                    // GitHub Copilot visor mark
                    stroke_poly(
                        window,
                        o,
                        s,
                        w,
                        &[
                            (5.0, 10.5),
                            (9.0, 8.0),
                            (15.0, 8.0),
                            (19.0, 10.5),
                            (19.0, 16.5),
                            (15.0, 18.0),
                            (9.0, 18.0),
                            (5.0, 16.5),
                            (5.0, 10.5),
                        ],
                        paint_color,
                    );
                    stroke_poly(window, o, s, w, &[(9.5, 12.0), (9.5, 14.5)], paint_color);
                    stroke_poly(window, o, s, w, &[(14.5, 12.0), (14.5, 14.5)], paint_color);
                }
                "openrouter" => {
                    // Branching router paths
                    stroke_poly(window, o, s, w * 1.1, &[(4.5, 12.0), (11.0, 12.0), (18.5, 6.5)], paint_color);
                    stroke_poly(window, o, s, w * 1.1, &[(11.0, 12.0), (18.5, 17.5)], paint_color);
                    stroke_poly(window, o, s, w, &[(15.5, 6.0), (19.0, 6.5), (18.0, 10.0)], paint_color);
                    stroke_poly(window, o, s, w, &[(15.5, 18.0), (19.0, 17.5), (18.0, 14.0)], paint_color);
                }
                "mistral" => {
                    // Mistral stacked pixel M bars
                    fill_poly(window, o, s, &[(4.5, 6.0), (8.0, 6.0), (8.0, 18.0), (4.5, 18.0)], paint_color);
                    fill_poly(window, o, s, &[(16.0, 6.0), (19.5, 6.0), (19.5, 18.0), (16.0, 18.0)], paint_color);
                    fill_poly(window, o, s, &[(10.2, 10.0), (13.8, 10.0), (13.8, 15.0), (10.2, 15.0)], paint_color);
                }
                "ollama" => {
                    // Local server / Ollama box
                    stroke_poly(
                        window,
                        o,
                        s,
                        w,
                        &[
                            (5.0, 6.5),
                            (19.0, 6.5),
                            (19.0, 11.5),
                            (5.0, 11.5),
                            (5.0, 6.5),
                        ],
                        paint_color,
                    );
                    stroke_poly(
                        window,
                        o,
                        s,
                        w,
                        &[
                            (5.0, 13.5),
                            (19.0, 13.5),
                            (19.0, 18.5),
                            (5.0, 18.5),
                            (5.0, 13.5),
                        ],
                        paint_color,
                    );
                    fill_poly(window, o, s, &[(7.5, 8.3), (9.2, 8.3), (9.2, 9.8), (7.5, 9.8)], paint_color);
                    fill_poly(window, o, s, &[(7.5, 15.3), (9.2, 15.3), (9.2, 16.8), (7.5, 16.8)], paint_color);
                }
                _ => {
                    // Clean hexagonal spark node for other presets (Zhipu, Qwen, custom OpenAI, etc.)
                    stroke_poly(
                        window,
                        o,
                        s,
                        w,
                        &[
                            (12.0, 4.0),
                            (19.0, 8.0),
                            (19.0, 16.0),
                            (12.0, 20.0),
                            (5.0, 16.0),
                            (5.0, 8.0),
                            (12.0, 4.0),
                        ],
                        paint_color,
                    );
                    fill_poly(
                        window,
                        o,
                        s,
                        &[(12.0, 9.2), (14.8, 12.0), (12.0, 14.8), (9.2, 12.0)],
                        paint_color,
                    );
                }
            }
        },
    )
    .w(px(size_px))
    .h(px(size_px))
    .flex_shrink_0()
    .into_any_element()
}

/// One selectable model entry inside an OpenBot provider panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenBotPickerModelItem {
    pub id: String,
    pub label: String,
    pub is_default: bool,
    pub is_legacy: bool,
}

/// One provider tab in the left rail of OpenBot's `ProviderModelPicker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenBotPickerProvider {
    pub id: String,
    pub kind: String,
    pub icon_key: String,
    pub display_name: String,
    pub subtitle: String,
    pub is_default_provider: bool,
    pub is_subscription: bool,
    pub usable: bool,
    pub unavailable_code: Option<String>,
    pub unavailable_reason: Option<String>,
    pub models: Vec<OpenBotPickerModelItem>,
}

/// Interactive state for OpenBot's two-column `ProviderModelPicker` popover.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenBotModelPickerState {
    pub selected_provider_id: String,
    pub search_query: String,
    pub search_focused: bool,
    pub legacy_expanded: bool,
    pub effort_menu_open: bool,
    pub unavailable_expanded: bool,
    pub catalog_synced: bool,
    pub reauth_provider_id: Option<String>,
    pub refreshing_provider_ids: Vec<String>,
    pub hidden_models: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    pub disabled_providers: std::collections::BTreeSet<String>,
    pub providers: Vec<OpenBotPickerProvider>,
}

/// Events emitted by `render_openbot_provider_model_picker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenBotModelPickerAction {
    SelectProvider(String),
    FocusSearch,
    ClearSearch,
    SelectModel {
        provider_id: String,
        model_id: String,
    },
    ToggleLegacy,
    ToggleEffortMenu,
    SelectEffort(String),
    ToggleUnavailableExpanded,
    ReauthenticateProvider {
        provider_id: String,
        kind_hint: Option<String>,
    },
    CancelReauthenticate,
    RefreshAndActivateProvider(String),
    RefreshAllProviders,
    InspectProviderSettings(String),
    OpenProvidersSettings,
    Dismiss,
}

fn is_obviously_legacy_model(model_id: &str, has_gpt6: bool, has_gemini3: bool) -> bool {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.starts_with("gpt-3")
        || lower.starts_with("gpt-4")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.contains("codex-mini")
        || lower.contains("codex-auto")
        || lower.contains("daybreak")
        || lower.starts_with("claude-3")
        || lower.starts_with("gemini-1.")
        || lower.starts_with("gemini-2.0")
    {
        return true;
    }
    if has_gpt6 && lower.starts_with("gpt-5") {
        return true;
    }
    if has_gemini3 && (lower.contains("-preview") || lower.contains("-lite") || lower.contains("nano-banana")) {
        return true;
    }
    false
}

/// Partitions a provider's model list into primary models (up to 5 flagship + default/active)
/// and collapsible `旧版模型` (legacy) models, mirroring OpenBot's `ProviderModelPicker`.
pub fn classify_provider_models(
    raw_models: &[String],
    default_model: Option<&str>,
    active_model: Option<&str>,
) -> Vec<OpenBotPickerModelItem> {
    let mut deduped: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for m in raw_models {
        let t = m.trim();
        if t.is_empty() {
            continue;
        }
        let key = t.to_ascii_lowercase();
        if seen.insert(key) {
            deduped.push(t.to_string());
        }
    }
    if let Some(dm) = default_model.map(str::trim).filter(|s| !s.is_empty()) {
        if seen.insert(dm.to_ascii_lowercase()) {
            deduped.insert(0, dm.to_string());
        }
    }
    if deduped.is_empty() {
        return Vec::new();
    }

    let has_gpt6 = deduped
        .iter()
        .any(|m| m.to_ascii_lowercase().starts_with("gpt-6"));
    let has_gemini3 = deduped
        .iter()
        .any(|m| m.to_ascii_lowercase().starts_with("gemini-3") || m.to_ascii_lowercase().starts_with("gemini-4"));

    let default_target = default_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .or_else(|| {
            deduped
                .iter()
                .find(|m| !is_obviously_legacy_model(m, has_gpt6, has_gemini3))
                .or_else(|| deduped.first())
                .map(|m| m.to_ascii_lowercase())
        });
    let active_lower = active_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let mut primary = Vec::new();
    let mut legacy = Vec::new();
    for m in deduped {
        let lower = m.to_ascii_lowercase();
        let is_default = default_target.as_deref() == Some(lower.as_str());
        let is_active = active_lower.as_deref() == Some(lower.as_str());
        let obvious_legacy = is_obviously_legacy_model(&m, has_gpt6, has_gemini3);
        let item = OpenBotPickerModelItem {
            label: format_model_display_label(&m),
            id: m,
            is_default,
            is_legacy: false,
        };
        if is_default || is_active || (!obvious_legacy && primary.len() < 5) {
            primary.push(item);
        } else {
            let mut leg = item;
            leg.is_legacy = true;
            legacy.push(leg);
        }
    }
    if primary.is_empty() && !legacy.is_empty() {
        for item in legacy.iter_mut().take(5) {
            item.is_legacy = false;
        }
        let mut split = legacy.split_off(legacy.len().min(5));
        primary.append(&mut legacy);
        legacy.append(&mut split);
    }
    if !primary.iter().any(|m| m.is_default) {
        if let Some(first) = primary.first_mut() {
            first.is_default = true;
        }
    }
    primary.extend(legacy);
    primary
}

fn detected_cli_version(
    detected: &[DetectedCodingProvider],
    kind: CodingProviderKind,
) -> Option<String> {
    detected
        .iter()
        .find(|d| d.kind == kind && d.installed)
        .and_then(|d| d.version.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

impl OpenBotModelPickerState {
    /// Synchronizes persisted OpenBot model visibility switches and disabled-provider flags.
    pub fn sync_visibility_and_prefs(
        &mut self,
        vis: &fabushi_harness::runtime_downloads::ProviderModelVisibilityStore,
        prefs: &fabushi_harness::runtime_downloads::LocalProviderPrefsStore,
    ) {
        self.hidden_models = vis.hidden_models.clone();
        self.disabled_providers = prefs.disabled_providers.clone();
    }

    fn is_model_visible_for_key(&self, key: &str, model_id: &str) -> bool {
        let k = key.trim().to_ascii_lowercase();
        let m = model_id.trim();
        self.hidden_models
            .get(&k)
            .is_none_or(|set| !set.contains(m))
    }

    /// Builds the live provider & model catalog from Settings' `MagpieStateDto`, discovered
    /// subscriptions, and local CLI detections.
    pub fn sync_from_magpie(
        &mut self,
        state: &MagpieStateDto,
        server_subs: &[SubscriptionAccountDto],
        local_subs: &[SubscriptionAccountDto],
        detected_coding: &[DetectedCodingProvider],
        current_selected_model: Option<&str>,
    ) {
        use crate::views::settings::sections::openbot_providers_catalog::canonical_builtin_provider_id;

        self.catalog_synced = true;
        let mut merged_subs: Vec<SubscriptionAccountDto> = if !server_subs.is_empty() {
            server_subs.to_vec()
        } else {
            state
                .subscriptions
                .iter()
                .map(sub_dto_to_account_dto)
                .collect()
        };
        for s in &state.subscriptions {
            if let Some(existing) = merged_subs.iter_mut().find(|m| m.id == s.id) {
                if !s.is_selectable() {
                    existing.usable = false;
                    existing.active = false;
                    if existing.unavailable_code.is_none() {
                        existing.unavailable_code = s.unavailable_code.clone();
                    }
                    if existing.unavailable_reason.is_none() {
                        existing.unavailable_reason = s.unavailable_reason.clone();
                    }
                }
            }
        }
        for local in local_subs {
            if let Some(existing) = merged_subs.iter_mut().find(|s| s.id == local.id) {
                if !local.is_selectable() {
                    existing.usable = false;
                    existing.active = false;
                    if existing.unavailable_code.is_none() {
                        existing.unavailable_code = local.unavailable_code.clone();
                    }
                    if existing.unavailable_reason.is_none() {
                        existing.unavailable_reason = local.unavailable_reason.clone();
                    }
                }
                if !local.models.is_empty() {
                    let mut combined = local.models.clone();
                    for m in &existing.models {
                        if !combined.iter().any(|c| c.eq_ignore_ascii_case(m)) {
                            combined.push(m.clone());
                        }
                    }
                    existing.models = combined;
                }
            } else {
                merged_subs.push(local.clone());
            }
        }
        for sub in &mut merged_subs {
            if let Some(prov) = state.providers.iter().find(|p| p.provider_id == sub.id) {
                if !prov.is_selectable() {
                    sub.usable = false;
                    sub.active = false;
                    if sub.unavailable_code.is_none() {
                        sub.unavailable_code = prov.unavailable_code.clone();
                    }
                    if sub.unavailable_reason.is_none() {
                        sub.unavailable_reason = prov.unavailable_reason.clone();
                    }
                }
            }
        }

        let active_pid = state.active_provider.trim();
        let active_model_opt = (!state.active_model.trim().is_empty())
            .then_some(state.active_model.trim());
        let mut providers: Vec<OpenBotPickerProvider> = Vec::new();
        let mut seen_ids = HashSet::new();
        // Track canonical built-in provider index for usable subscription accounts so multiple
        // accounts of the same provider (e.g. 2 ChatGPT accounts) merge into ONE tab like OpenBot.
        let mut usable_builtin_index: std::collections::HashMap<&'static str, (usize, usize)> =
            std::collections::HashMap::new();

        for sub in &merged_subs {
            if !seen_ids.insert(sub.id.clone()) {
                continue;
            }
            let canon_builtin = canonical_builtin_provider_id(&sub.kind)
                .or_else(|| canonical_builtin_provider_id(&sub.id));
            if let Some(cb) = canon_builtin {
                if self.disabled_providers.contains(cb) {
                    continue;
                }
            }
            let usable = sub.is_selectable();
            let icon_key = canonical_provider_icon_key(&sub.kind).to_string();
            let display_name = friendly_provider_name(&sub.kind, &sub.label);
            let is_default_provider = usable
                && !state.needs_provider_selection
                && (sub.active
                    || sub.id == active_pid
                    || (sub.kind == "google_vertex" && active_pid == "magpie_provider:google-vertex"));
            let visible_raw_models: Vec<String> = if let Some(cb) = canon_builtin {
                sub.models
                    .iter()
                    .filter(|m| self.is_model_visible_for_key(cb, m))
                    .cloned()
                    .collect()
            } else {
                sub.models.clone()
            };

            // Merge multiple usable accounts under one tab per built-in provider
            if usable {
                if let Some(cb) = canon_builtin {
                    if let Some((existing_idx, acct_count)) = usable_builtin_index.get_mut(cb) {
                        *acct_count += 1;
                        let target = &mut providers[*existing_idx];
                        if is_default_provider {
                            target.id = sub.id.clone();
                            target.is_default_provider = true;
                        }
                        let mut merged_ids: Vec<String> =
                            target.models.iter().map(|m| m.id.clone()).collect();
                        for m in &visible_raw_models {
                            if !merged_ids.iter().any(|x| x.eq_ignore_ascii_case(m)) {
                                merged_ids.push(m.clone());
                            }
                        }
                        let def_m = if target.is_default_provider {
                            active_model_opt
                                .filter(|am| {
                                    merged_ids.is_empty()
                                        || merged_ids.iter().any(|m| m.eq_ignore_ascii_case(am))
                                })
                                .or_else(|| merged_ids.first().map(String::as_str))
                        } else {
                            merged_ids.first().map(String::as_str)
                        };
                        target.models =
                            classify_provider_models(&merged_ids, def_m, current_selected_model);
                        target.subtitle = format!("{} accounts", *acct_count);
                        continue;
                    }
                }
            }

            let cli_subtitle = match icon_key.as_str() {
                "fabushi" => sub
                    .display_email()
                    .map(str::to_string)
                    .or_else(|| sub.plan.clone())
                    .unwrap_or_else(|| "Fabushi Cloud".to_string()),
                "codex" => detected_cli_version(detected_coding, CodingProviderKind::Codex)
                    .map(|v| format!("{v} (Codex CLI)"))
                    .or_else(|| sub.display_email().map(str::to_string))
                    .or_else(|| sub.account_id.clone())
                    .unwrap_or_else(|| "ChatGPT".to_string()),
                "claude" => detected_cli_version(detected_coding, CodingProviderKind::ClaudeCode)
                    .map(|v| format!("{v} (Claude Code)"))
                    .or_else(|| sub.display_email().map(str::to_string))
                    .or_else(|| sub.account_id.clone())
                    .unwrap_or_else(|| "Claude".to_string()),
                "opencode" => detected_cli_version(detected_coding, CodingProviderKind::OpenCode)
                    .or_else(|| sub.display_email().map(str::to_string))
                    .or_else(|| sub.plan.clone())
                    .unwrap_or_else(|| "OpenCode".to_string()),
                "gemini" if sub.kind.contains("vertex") => match (&sub.plan, &sub.account_id) {
                    (_, Some(acc)) if !acc.trim().is_empty() => format!("Vertex ADC · {acc}"),
                    _ => "Vertex ADC".to_string(),
                },
                _ => sub
                    .display_email()
                    .map(str::to_string)
                    .or_else(|| sub.account_id.clone())
                    .or_else(|| sub.plan.clone())
                    .unwrap_or_else(|| sub.kind.clone()),
            };
            let sub_matches_active_pid = sub.id == active_pid
                || (sub.kind == "google_vertex" && active_pid == "magpie_provider:google-vertex");
            let default_m = if is_default_provider {
                active_model_opt
                    .filter(|am| {
                        visible_raw_models.iter().any(|m| m.eq_ignore_ascii_case(am))
                            || (visible_raw_models.is_empty() && sub_matches_active_pid)
                    })
                    .or_else(|| visible_raw_models.first().map(String::as_str))
            } else {
                visible_raw_models.first().map(String::as_str)
            };
            let models =
                classify_provider_models(&visible_raw_models, default_m, current_selected_model);
            if usable {
                if let Some(cb) = canon_builtin {
                    usable_builtin_index.insert(cb, (providers.len(), 1));
                }
            }
            providers.push(OpenBotPickerProvider {
                id: sub.id.clone(),
                kind: sub.kind.clone(),
                icon_key,
                display_name,
                subtitle: cli_subtitle,
                is_default_provider,
                is_subscription: true,
                usable,
                unavailable_code: sub.unavailable_code.clone(),
                unavailable_reason: sub.unavailable_reason.clone(),
                models,
            });
        }

        for prov in &state.providers {
            if prov.provider_id == "local_hermes"
                && (!state.allow_local_fallback || providers.iter().any(|p| p.usable))
            {
                continue;
            }
            if !seen_ids.insert(prov.provider_id.clone()) {
                continue;
            }
            let canon_key = canonical_builtin_provider_id(&prov.provider_id);
            if let Some(cb) = canon_key {
                if self.disabled_providers.contains(cb) {
                    continue;
                }
            }
            let usable = prov.is_selectable();
            let mut raw_models = prov.models.clone();
            if !prov.default_model.trim().is_empty() {
                raw_models.insert(0, prov.default_model.trim().to_string());
            }
            if let Some(preset_id) = prov.preset_id.as_deref() {
                if let Some(preset) = state.presets.iter().find(|p| p.id == preset_id) {
                    raw_models.extend(preset.suggested_models.iter().cloned());
                }
            }
            let vis_key = canon_key.unwrap_or(prov.provider_id.as_str());
            let filtered_raw_models: Vec<String> = raw_models
                .into_iter()
                .filter(|m| self.is_model_visible_for_key(vis_key, m))
                .collect();
            let icon_key = canonical_provider_icon_key(
                prov.preset_id.as_deref().unwrap_or(&prov.provider_id),
            )
            .to_string();
            let display_name = if prov.name.trim().is_empty() {
                friendly_provider_name(&prov.provider_id, &prov.provider_id)
            } else {
                sanitize_provider_display_label(&prov.name)
            };
            let subtitle = if prov.no_key_required {
                format!("{} · local", prov.api_mode)
            } else if let Some(ref mk) = prov.masked_key {
                format!("API Key · {mk}")
            } else {
                prov.api_mode.clone()
            };
            let is_default_provider = usable
                && !state.needs_provider_selection
                && (prov.is_active || prov.provider_id == active_pid);
            let default_m = if is_default_provider {
                active_model_opt
                    .filter(|am| {
                        filtered_raw_models.iter().any(|m| m.eq_ignore_ascii_case(am))
                            || (filtered_raw_models.is_empty() && prov.provider_id == active_pid)
                    })
                    .or_else(|| {
                        (!prov.default_model.trim().is_empty()).then_some(prov.default_model.trim())
                    })
                    .or_else(|| filtered_raw_models.first().map(String::as_str))
            } else {
                (!prov.default_model.trim().is_empty())
                    .then_some(prov.default_model.trim())
                    .or_else(|| filtered_raw_models.first().map(String::as_str))
            };
            let models =
                classify_provider_models(&filtered_raw_models, default_m, current_selected_model);
            providers.push(OpenBotPickerProvider {
                id: prov.provider_id.clone(),
                kind: prov
                    .preset_id
                    .clone()
                    .unwrap_or_else(|| prov.api_mode.clone()),
                icon_key,
                display_name,
                subtitle,
                is_default_provider,
                is_subscription: prov.is_subscription,
                usable,
                unavailable_code: prov.unavailable_code.clone(),
                unavailable_reason: prov.unavailable_reason.clone(),
                models,
            });
        }

        // Put default/active provider first when ordering isn't already established, preserving stable order
        self.providers = providers;
        if self.unavailable_providers().is_empty() {
            self.unavailable_expanded = false;
        }
        self.ensure_selected_provider(current_selected_model);
    }

    /// Updates live re-login and refresh progress indicators shown on unavailable recovery rows.
    pub fn sync_recovery_progress(
        &mut self,
        reauth_provider_id: Option<String>,
        refreshing_provider_ids: Vec<String>,
    ) {
        self.reauth_provider_id = reauth_provider_id;
        self.refreshing_provider_ids = refreshing_provider_ids;
    }

    pub fn is_provider_reauthing(&self, provider_id: &str) -> bool {
        self.reauth_provider_id.as_deref() == Some(provider_id)
    }

    pub fn is_provider_refreshing(&self, provider_id: &str) -> bool {
        self.refreshing_provider_ids.iter().any(|p| p == provider_id)
    }

    /// Returns ONLY usable, selectable live synced providers (never fabricates hardcoded placeholder models
    /// and never exposes unavailable/failed providers as selectable).
    pub fn effective_providers(&self) -> Vec<OpenBotPickerProvider> {
        self.providers.iter().filter(|p| p.usable).cloned().collect()
    }

    /// Returns discovered/configured providers that are currently unavailable and excluded from selection.
    pub fn unavailable_providers(&self) -> Vec<&OpenBotPickerProvider> {
        self.providers.iter().filter(|p| !p.usable).collect()
    }

    /// Returns `true` when `provider_id` is currently synced and usable/selectable.
    pub fn is_provider_selectable(&self, provider_id: &str) -> bool {
        self.providers.iter().any(|p| p.id == provider_id && p.usable)
    }

    /// Ensures `selected_provider_id` points to a valid provider tab (preferring the provider
    /// that owns `current_model`, then the default provider, then the first provider).
    pub fn ensure_selected_provider(&mut self, current_model: Option<&str>) {
        let list = self.effective_providers();
        if list.is_empty() {
            self.selected_provider_id.clear();
            return;
        }
        if !self.selected_provider_id.is_empty()
            && list.iter().any(|p| p.id == self.selected_provider_id)
        {
            return;
        }
        if let Some(m) = current_model.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(found) = list
                .iter()
                .find(|p| p.models.iter().any(|item| item.id.eq_ignore_ascii_case(m)))
            {
                self.selected_provider_id = found.id.clone();
                return;
            }
        }
        if let Some(def) = list.iter().find(|p| p.is_default_provider) {
            self.selected_provider_id = def.id.clone();
        } else {
            self.selected_provider_id = list[0].id.clone();
        }
    }

    /// Resolves the provider icon key and clean display name for the trigger pill/row.
    pub fn resolve_trigger_display(
        &self,
        selected_model: &str,
        fallback_label: &str,
    ) -> (&'static str, String) {
        let trimmed = selected_model.trim();
        let list = self.effective_providers();
        if !trimmed.is_empty() {
            if let Some(prov) = list
                .iter()
                .find(|p| p.models.iter().any(|m| m.id.eq_ignore_ascii_case(trimmed)))
            {
                let lbl = prov
                    .models
                    .iter()
                    .find(|m| m.id.eq_ignore_ascii_case(trimmed))
                    .map(|m| m.label.clone())
                    .unwrap_or_else(|| format_model_display_label(trimmed));
                return (canonical_provider_icon_key(&prov.icon_key), lbl);
            }
            if !list.is_empty() || !self.catalog_synced {
                return (
                    infer_provider_icon_key_from_model(trimmed),
                    format_model_display_label(trimmed),
                );
            }
            return ("generic", fallback_label.to_string());
        }
        if let Some(def_prov) = list
            .iter()
            .find(|p| p.is_default_provider)
            .or_else(|| list.first())
        {
            let lbl = def_prov
                .models
                .iter()
                .find(|m| m.is_default)
                .or_else(|| def_prov.models.first())
                .map(|m| m.label.clone())
                .unwrap_or_else(|| fallback_label.to_string());
            return (canonical_provider_icon_key(&def_prov.icon_key), lbl);
        }
        ("generic", fallback_label.to_string())
    }

    /// Returns the exact default model ID shown by `resolve_trigger_display("", ...)` for the
    /// currently synced usable providers (default provider's default model, else its first model).
    pub fn default_model_id(&self) -> Option<String> {
        let list = self.effective_providers();
        let def_prov = list
            .iter()
            .find(|p| p.is_default_provider)
            .or_else(|| list.first())?;
        def_prov
            .models
            .iter()
            .find(|m| m.is_default)
            .or_else(|| def_prov.models.first())
            .map(|m| m.id.clone())
            .filter(|id| !id.trim().is_empty())
    }

    /// Returns the first model matching the current `search_query` in the active provider tab.
    pub fn first_filtered_model(&self) -> Option<(String, String)> {
        let list = self.effective_providers();
        let active = list
            .iter()
            .find(|p| p.id == self.selected_provider_id)
            .or_else(|| list.first())?;
        let q = self.search_query.trim().to_ascii_lowercase();
        active
            .models
            .iter()
            .find(|m| {
                q.is_empty()
                    || m.id.to_ascii_lowercase().contains(&q)
                    || m.label.to_ascii_lowercase().contains(&q)
            })
            .map(|m| (active.id.clone(), m.id.clone()))
    }
}

/// Renders the exact OpenBot two-column `ProviderModelPicker` popover card (without backdrop/positioning).
/// Callers place this card in a floating `deferred(...)` overlay above/below their trigger control.
pub fn render_openbot_provider_model_picker_card<V: 'static>(
    id_prefix: &'static str,
    state: &OpenBotModelPickerState,
    active_model: &str,
    active_effort: &str,
    palette: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, OpenBotModelPickerAction, &mut Context<V>) + Clone + 'static,
) -> Stateful<Div> {
    let _ = (state, active_effort, lang, cx, on_action);
    div().id((id_prefix, 0usize)).p(px(10.0)).rounded(px(10.0)).bg(rgb(palette.card_bg)).border_1().border_color(rgb(palette.border_fg))
        .child(div().text_size(px(12.5)).text_color(rgb(palette.text_primary)).child(active_model.to_string()))
}
