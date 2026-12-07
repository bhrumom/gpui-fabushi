//! General-purpose Unicode/CJK/Latin intent and domain matcher for bound Mini Apps.
//!
//! Scores bound Mini Apps, their tools, JSON Schema `enum`/`const` parameter values,
//! `domain_keywords`, `intents`/`examples`, and resource previews against user turns with
//! zero hardcoded domain keywords.

use std::cmp::Ordering;
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::manifest::{
    BoundMiniAppContext, MiniAppRoutingPolicy, MiniAppToolSpec, is_dom_fallback_tool,
    merge_capabilities,
};

const MAX_SCHEMA_WALK_DEPTH: usize = 16;

/// Ranked tool match produced by [`match_bound_miniapps_for_turn`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchedMiniAppTool {
    pub bot_username: String,
    pub short_name: String,
    pub tool_name: String,
    pub score: f64,
    pub reasons: Vec<String>,
}

/// Ranked bound Mini-App match produced by [`match_bound_miniapps_for_turn`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchedMiniApp {
    pub bot_username: String,
    pub short_name: String,
    pub title: String,
    pub routing_policy: MiniAppRoutingPolicy,
    pub score: f64,
    pub reasons: Vec<String>,
}

/// Turn-level routing & scene-activation decision derived from bound Mini Apps.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MiniAppIntentMatch {
    pub should_activate_miniapp_scene: bool,
    pub requires_tool_grounded_response: bool,
    pub matched_apps: Vec<MatchedMiniApp>,
    pub matched_tools: Vec<MatchedMiniAppTool>,
}

/// General-purpose intent & domain matcher scoring all bound Mini Apps and their tools/resources
/// against `user_text` with zero hardcoded domain keywords.
///
/// Automatically extracts and matches JSON Schema `enum`/`const` values, `domain_keywords`,
/// tool `intents`/`examples`/`name`/`title`/`description`, app `title`/`description`, and
/// resource previews across Unicode/CJK/Latin text.
pub fn match_bound_miniapps_for_turn(
    user_text: &str,
    apps: &[BoundMiniAppContext],
) -> MiniAppIntentMatch {
    let query = NormalizedQuery::new(user_text);
    if query.compact.is_empty() || apps.is_empty() {
        return MiniAppIntentMatch::default();
    }

    let mut matched_apps = Vec::new();
    let mut matched_tools = Vec::new();
    let mut requires_grounded = false;

    for app in apps {
        let merged = merge_capabilities(
            app.manifest.as_ref(),
            &app.runtime_tools,
            &app.runtime_resources,
        );
        let mut app_score = 0.0f64;
        let mut app_reasons = Vec::new();
        let mut explicit_ref_hit = false;

        let effective_title = if !app.title.trim().is_empty() {
            app.title.as_str()
        } else {
            app.manifest
                .as_ref()
                .and_then(|m| m.title.as_deref())
                .unwrap_or("")
        };
        if query.matches_exact_phrase(effective_title) {
            app_score += 5.5;
            explicit_ref_hit = true;
            app_reasons.push(format!("app_title:{effective_title}"));
        } else {
            let overlap = query.token_overlap_score(effective_title);
            if overlap >= 0.5 {
                app_score += 3.0 * overlap;
                app_reasons.push(format!("app_title_partial:{effective_title}"));
            }
        }
        let bot_ref = format!("@{}", app.bot_username.trim_start_matches('@').to_lowercase());
        if query.matches_exact_phrase(&app.short_name)
            || (!app.bot_username.is_empty() && query.raw_lower.contains(&bot_ref))
        {
            app_score += 5.0;
            explicit_ref_hit = true;
            app_reasons.push(format!("app_ref:{}", app.short_name));
        }

        let effective_desc = if !app.description.trim().is_empty() {
            app.description.as_str()
        } else {
            app.manifest
                .as_ref()
                .and_then(|m| m.description.as_deref())
                .unwrap_or("")
        };
        let desc_overlap = query.token_overlap_score(effective_desc);
        if desc_overlap >= 0.25 {
            app_score += (desc_overlap * 3.5).min(3.0);
            app_reasons.push("app_description".to_string());
        }

        let mut best_kw_partial: Option<(f64, &str)> = None;
        let mut exact_kw_hit = false;
        for kw in &merged.domain_keywords {
            if query.matches_exact_phrase(kw) {
                app_score += 5.0;
                exact_kw_hit = true;
                app_reasons.push(format!("domain_keyword:{kw}"));
            } else if !exact_kw_hit {
                let ov = query.token_overlap_score(kw);
                if ov >= 0.6 && best_kw_partial.is_none_or(|(best, _)| ov > best) {
                    best_kw_partial = Some((ov, kw.as_str()));
                }
            }
        }
        if !exact_kw_hit {
            if let Some((ov, kw)) = best_kw_partial {
                app_score += 3.0 * ov;
                app_reasons.push(format!("domain_keyword_overlap:{kw}"));
            }
        }

        for res in &merged.resources {
            if let Some(preview) = res.spec.inline_preview.as_deref() {
                for seg in split_preview_items(preview) {
                    if query.matches_exact_phrase(seg) {
                        app_score += 3.5;
                        app_reasons.push(format!("resource_preview:{seg}"));
                        break;
                    }
                }
            }
            if query.matches_exact_phrase(&res.spec.name) {
                app_score += 2.5;
                app_reasons.push(format!("resource_name:{}", res.spec.name));
            } else {
                let r_ov = query.token_overlap_score(&res.spec.description);
                if r_ov >= 0.4 {
                    app_score += 2.0 * r_ov;
                    app_reasons.push(format!("resource_desc:{}", res.spec.uri));
                }
            }
        }

        let mut best_tool_score = 0.0f64;
        let mut local_tools = Vec::new();
        for mt in &merged.tools {
            if !mt.declared && (is_dom_fallback_tool(&mt.spec.name) || mt.spec.name == "get_state")
            {
                continue;
            }
            let (t_score, t_reasons, tool_name_hit) = score_tool_for_query(&query, &mt.spec);
            if tool_name_hit {
                explicit_ref_hit = true;
            }
            if t_score > 0.0 {
                best_tool_score = best_tool_score.max(t_score);
                local_tools.push(MatchedMiniAppTool {
                    bot_username: app.bot_username.clone(),
                    short_name: app.short_name.clone(),
                    tool_name: mt.spec.name.clone(),
                    score: t_score,
                    reasons: t_reasons,
                });
            }
        }

        if merged.routing_policy == MiniAppRoutingPolicy::ExplicitOnly && !explicit_ref_hit {
            continue;
        }

        let open_bonus = if app.is_open && (app_score > 0.0 || best_tool_score > 0.0) {
            0.5
        } else {
            0.0
        };
        let combined_score = app_score + best_tool_score + open_bonus;
        let threshold = match merged.routing_policy {
            MiniAppRoutingPolicy::ExplicitOnly => 4.0,
            MiniAppRoutingPolicy::DomainAssist => 3.0,
            MiniAppRoutingPolicy::PrimaryDomainSurface => 2.5,
        };
        if combined_score >= threshold {
            if merged.routing_policy == MiniAppRoutingPolicy::PrimaryDomainSurface
                && (combined_score >= 4.0 || best_tool_score >= 3.5)
            {
                requires_grounded = true;
            }
            matched_apps.push(MatchedMiniApp {
                bot_username: app.bot_username.clone(),
                short_name: app.short_name.clone(),
                title: effective_title.to_string(),
                routing_policy: merged.routing_policy,
                score: combined_score,
                reasons: app_reasons,
            });
            matched_tools.extend(local_tools);
        }
    }

    matched_apps.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.short_name.cmp(&b.short_name))
    });
    matched_tools.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.tool_name.cmp(&b.tool_name))
    });

    MiniAppIntentMatch {
        should_activate_miniapp_scene: !matched_apps.is_empty(),
        requires_tool_grounded_response: requires_grounded,
        matched_apps,
        matched_tools,
    }
}

fn score_tool_for_query(query: &NormalizedQuery, tool: &MiniAppToolSpec) -> (f64, Vec<String>, bool) {
    let mut score = 0.0f64;
    let mut reasons = Vec::new();
    let mut exact_name_hit = false;

    if query.raw_lower.contains(&tool.name.to_ascii_lowercase()) {
        score += 6.0;
        exact_name_hit = true;
        reasons.push(format!("tool_name:{}", tool.name));
    } else {
        let name_ov = query.token_overlap_score(&tool.name);
        if name_ov >= 0.4 {
            score += 2.5 * name_ov;
            reasons.push(format!("tool_name_tokens:{}", tool.name));
        }
    }
    if query.matches_exact_phrase(&tool.title) {
        score += 4.5;
        reasons.push(format!("tool_title:{}", tool.title));
    } else {
        let ov = query.token_overlap_score(&tool.title);
        if ov >= 0.4 {
            score += 2.5 * ov;
            reasons.push("tool_title_overlap".to_string());
        }
    }
    let mut best_intent: Option<(f64, String)> = None;
    for intent in &tool.intents {
        if query.matches_exact_phrase(intent) {
            best_intent = Some((7.0, format!("intent:{intent}")));
            break;
        }
        let ov = query.token_overlap_score(intent);
        let candidate = if ov >= 0.5 {
            Some((4.5 * ov, format!("intent_overlap:{intent}")))
        } else {
            let (lat_h, cjk_h) = query.distinct_overlap_hits(intent);
            let total_distinct = lat_h + cjk_h;
            (total_distinct >= 2).then(|| {
                let s = (3.0 + 0.5 * (total_distinct - 2) as f64).min(4.0);
                (s, format!("intent_multi:{intent}"))
            })
        };
        if let Some((cand_score, cand_reason)) = candidate {
            if best_intent.as_ref().is_none_or(|(best, _)| cand_score > *best) {
                best_intent = Some((cand_score, cand_reason));
            }
        }
    }
    if let Some((s, reason)) = best_intent {
        score += s;
        reasons.push(reason);
    }

    let mut best_example: Option<(f64, String)> = None;
    for ex in &tool.examples {
        if query.matches_exact_phrase(ex) {
            best_example = Some((6.0, format!("example:{ex}")));
            break;
        }
        let ov = query.token_overlap_score(ex);
        let candidate = if ov >= 0.5 {
            Some((3.5 * ov, format!("example_overlap:{ex}")))
        } else {
            let (lat_h, cjk_h) = query.distinct_overlap_hits(ex);
            let total_distinct = lat_h + cjk_h;
            (total_distinct >= 2).then(|| {
                let s = (3.5 + 0.5 * (total_distinct - 2) as f64).min(4.5);
                (s, format!("example_multi:{ex}"))
            })
        };
        if let Some((cand_score, cand_reason)) = candidate {
            if best_example.as_ref().is_none_or(|(best, _)| cand_score > *best) {
                best_example = Some((cand_score, cand_reason));
            }
        }
    }
    if let Some((s, reason)) = best_example {
        score += s;
        reasons.push(reason);
    }
    let desc_ov = query.token_overlap_score(&tool.description);
    if desc_ov >= 0.3 {
        score += (desc_ov * 3.0).min(2.5);
        reasons.push("tool_description".to_string());
    }

    let mut enum_values = Vec::new();
    let mut schema_hints = Vec::new();
    collect_schema_match_signals(&tool.input_schema, 0, &mut enum_values, &mut schema_hints);
    let mut enum_hits = 0usize;
    for val in &enum_values {
        if query.matches_exact_phrase(val) {
            score += 6.0;
            reasons.push(format!("schema_enum:{val}"));
            enum_hits += 1;
            if enum_hits >= 3 {
                break;
            }
        }
    }
    if enum_hits == 0 {
        let mut best_hint = 0.0f64;
        for hint in &schema_hints {
            let ov = query.token_overlap_score(hint);
            if ov >= 0.5 && ov > best_hint {
                best_hint = ov;
            }
        }
        if best_hint >= 0.5 {
            score += 2.0 * best_hint;
            reasons.push("schema_hint".to_string());
        }
    }

    (score, reasons, exact_name_hit)
}

fn collect_schema_match_signals(
    val: &Value,
    depth: usize,
    enums: &mut Vec<String>,
    hints: &mut Vec<String>,
) {
    if depth >= MAX_SCHEMA_WALK_DEPTH {
        return;
    }
    let Some(obj) = val.as_object() else { return };
    if let Some(Value::Array(items)) = obj.get("enum") {
        for s in items.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            enums.push(s.to_string());
        }
    }
    if let Some(s) = obj.get("const").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        enums.push(s.to_string());
    }
    for key in ["description", "title"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            hints.push(s.to_string());
        }
    }
    if let Some(Value::Object(props)) = obj.get("properties") {
        for (prop_name, prop_val) in props {
            if prop_name.len() >= 3 {
                hints.push(prop_name.clone());
            }
            collect_schema_match_signals(prop_val, depth + 1, enums, hints);
        }
    }
    if let Some(items) = obj.get("items") {
        collect_schema_match_signals(items, depth + 1, enums, hints);
    }
    for comb in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(branches)) = obj.get(comb) {
            for branch in branches {
                collect_schema_match_signals(branch, depth + 1, enums, hints);
            }
        }
    }
}

struct NormalizedQuery {
    raw_lower: String,
    spaced_padded: String,
    compact: String,
    latin_tokens: HashSet<String>,
    cjk_bigrams: HashSet<String>,
}

impl NormalizedQuery {
    fn new(raw: &str) -> Self {
        let norm = normalize_match_text(raw);
        let compact: String = norm.chars().filter(|c| !c.is_whitespace()).collect();
        let latin_tokens = extract_latin_tokens(raw);
        let cjk_bigrams = extract_cjk_bigrams(&compact);
        Self {
            raw_lower: raw.to_lowercase(),
            spaced_padded: format!(" {norm} "),
            compact,
            latin_tokens,
            cjk_bigrams,
        }
    }

    fn matches_exact_phrase(&self, phrase: &str) -> bool {
        let norm = normalize_match_text(phrase);
        let compact: String = norm.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.is_empty() {
            return false;
        }
        let cjk_count = compact.chars().filter(|&c| is_cjk(c)).count();
        if cjk_count >= 2 {
            return self.compact.contains(&compact);
        }
        if cjk_count == 1 && compact.chars().count() == 1 {
            return false;
        }
        if norm.contains(' ') {
            self.spaced_padded.contains(&format!(" {norm} "))
        } else {
            norm.len() >= 2 && !is_latin_stopword(&norm) && self.latin_tokens.contains(&norm)
        }
    }

    fn token_overlap_score(&self, candidate: &str) -> f64 {
        let norm = normalize_match_text(candidate);
        let compact: String = norm.chars().filter(|c| !c.is_whitespace()).collect();
        let cand_latin = extract_latin_tokens(candidate);
        let cand_cjk = extract_cjk_bigrams(&compact);
        let total = cand_latin.len() + cand_cjk.len();
        if total == 0 {
            return 0.0;
        }
        let latin_hits = cand_latin.iter().filter(|t| self.latin_tokens.contains(*t)).count();
        let cjk_hits = cand_cjk.iter().filter(|bg| self.cjk_bigrams.contains(*bg)).count();
        let hits = latin_hits + cjk_hits;
        if hits == 0 || (latin_hits == 0 && cand_cjk.len() >= 4 && cjk_hits < 2) {
            return 0.0;
        }
        hits as f64 / total as f64
    }

    fn distinct_overlap_hits(&self, candidate: &str) -> (usize, usize) {
        let cand_latin = extract_latin_tokens(candidate);
        let latin_hits = cand_latin
            .iter()
            .filter(|t| self.latin_tokens.contains(*t))
            .count();

        let norm = normalize_match_text(candidate);
        let compact: String = norm.chars().filter(|c| !c.is_whitespace()).collect();
        let mut seen_cjk: HashSet<String> = HashSet::new();
        let mut run: Vec<char> = Vec::new();
        let mut flush = |r: &mut Vec<char>| {
            let mut i = 0usize;
            while i + 1 < r.len() {
                let mut bg = String::with_capacity(8);
                bg.push(r[i]);
                bg.push(r[i + 1]);
                if self.cjk_bigrams.contains(&bg) && seen_cjk.insert(bg) {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            r.clear();
        };
        for ch in compact.chars() {
            if is_cjk(ch) {
                run.push(ch);
            } else {
                flush(&mut run);
            }
        }
        flush(&mut run);
        (latin_hits, seen_cjk.len())
    }
}

fn split_preview_items(preview: &str) -> impl Iterator<Item = &str> {
    preview
        .split([',', '，', '、', ';', '；', '|', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

fn normalize_match_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_ws = true;
    for ch in input.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || is_cjk(ch) {
            out.push(ch);
            prev_ws = false;
        } else if !prev_ws {
            out.push(' ');
            prev_ws = true;
        }
    }
    out.trim().to_string()
}

fn extract_latin_tokens(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut orig = String::new();
    let flush = |buf: &mut String, set: &mut HashSet<String>| {
        if buf.is_empty() {
            return;
        }
        let lower = buf.to_ascii_lowercase();
        if lower.len() >= 2 && !is_latin_stopword(&lower) {
            set.insert(lower.clone());
        }
        let bytes = buf.as_bytes();
        let mut start = 0usize;
        for i in 1..bytes.len() {
            if bytes[i].is_ascii_uppercase() && bytes[i - 1].is_ascii_lowercase() && i > start {
                let seg = &lower[start..i];
                if seg.len() >= 2 && !is_latin_stopword(seg) {
                    set.insert(seg.to_string());
                }
                start = i;
            }
        }
        if start > 0 && start < bytes.len() {
            let seg = &lower[start..];
            if seg.len() >= 2 && !is_latin_stopword(seg) {
                set.insert(seg.to_string());
            }
        }
        buf.clear();
    };
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            orig.push(ch);
        } else {
            flush(&mut orig, &mut out);
        }
    }
    flush(&mut orig, &mut out);
    out
}

fn extract_cjk_bigrams(compact: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut run: Vec<char> = Vec::new();
    let flush = |r: &mut Vec<char>, set: &mut HashSet<String>| {
        for w in r.windows(2) {
            let mut bg = String::with_capacity(8);
            bg.push(w[0]);
            bg.push(w[1]);
            set.insert(bg);
        }
        r.clear();
    };
    for ch in compact.chars() {
        if is_cjk(ch) {
            run.push(ch);
        } else {
            flush(&mut run, &mut out);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn is_latin_stopword(word: &str) -> bool {
    matches!(
        word,
        "the" | "and" | "for" | "are" | "but" | "not" | "you" | "all" | "can" | "was" | "one"
            | "our" | "out" | "with" | "this" | "that" | "from" | "have" | "they" | "will"
            | "your" | "into" | "what" | "when" | "please" | "want" | "need" | "help" | "to"
            | "in" | "is" | "it" | "of" | "on" | "or" | "an" | "as" | "at" | "be" | "by"
            | "do" | "go" | "if" | "me" | "my" | "no" | "so" | "up" | "us" | "we"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::miniapp::manifest::{MiniAppCapabilityManifest, MiniAppExecutionSurface};
    use serde_json::json;

    fn coffee_app() -> BoundMiniAppContext {
        BoundMiniAppContext {
            bot_username: "beancraft_bot".into(),
            short_name: "coffee".into(),
            title: "BeanCraft Coffee".into(),
            description: "Order specialty espresso and seasonal drinks".into(),
            web_url: "https://coffee.example.com".into(),
            is_verified_first_party: false,
            manifest: Some(MiniAppCapabilityManifest {
                routing_policy: MiniAppRoutingPolicy::PrimaryDomainSurface,
                tools: vec![MiniAppToolSpec {
                    name: "place_drink_order".into(),
                    title: "Place Drink Order".into(),
                    description: "Create a coffee pickup order".into(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "drink": { "type": "string", "enum": ["latte", "americano", "matcha", "生椰拿铁"] },
                            "milk": { "type": "string", "enum": ["oat", "whole", "almond"] }
                        },
                        "required": ["drink"]
                    }),
                    execution_surface: MiniAppExecutionSurface::Hybrid,
                    ..MiniAppToolSpec::default()
                }],
                ..MiniAppCapabilityManifest::default()
            }),
            ..BoundMiniAppContext::default()
        }
    }

    fn sutra_app_enum_only() -> BoundMiniAppContext {
        BoundMiniAppContext {
            bot_username: "dharma_bot".into(),
            short_name: "scriptures".into(),
            title: "经藏传播助手".into(),
            description: "在线传递与阅读经典文本".into(),
            web_url: "https://dharma.example.com".into(),
            is_verified_first_party: true,
            manifest: Some(MiniAppCapabilityManifest {
                routing_policy: MiniAppRoutingPolicy::PrimaryDomainSurface,
                tools: vec![MiniAppToolSpec {
                    name: "send_scripture".into(),
                    title: "传递经典".into(),
                    description: "选择经典并开始全球传递".into(),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "sutra": { "type": "string", "enum": ["金刚经", "心经", "法华经"] } }
                    }),
                    ..MiniAppToolSpec::default()
                }],
                ..MiniAppCapabilityManifest::default()
            }),
            ..BoundMiniAppContext::default()
        }
    }

    #[test]
    fn schema_enum_matching_works_for_3p_coffee_and_sutra_without_hardcoded_keywords() {
        let apps = vec![coffee_app(), sutra_app_enum_only()];

        let en_coffee = match_bound_miniapps_for_turn("can I order an iced oat latte?", &apps);
        assert!(en_coffee.should_activate_miniapp_scene);
        assert!(en_coffee.requires_tool_grounded_response);
        assert_eq!(en_coffee.matched_apps[0].short_name, "coffee");
        assert_eq!(en_coffee.matched_tools[0].tool_name, "place_drink_order");
        assert!(en_coffee.matched_tools[0].reasons.iter().any(|r| r == "schema_enum:latte"));

        let zh_coffee = match_bound_miniapps_for_turn("帮我点一杯生椰拿铁", &apps);
        assert!(zh_coffee.should_activate_miniapp_scene);
        assert_eq!(zh_coffee.matched_apps[0].short_name, "coffee");

        let zh_sutra = match_bound_miniapps_for_turn("发送金刚经", &apps);
        assert!(zh_sutra.should_activate_miniapp_scene);
        assert!(zh_sutra.requires_tool_grounded_response);
        assert_eq!(zh_sutra.matched_apps[0].short_name, "scriptures");
        assert_eq!(zh_sutra.matched_tools[0].tool_name, "send_scripture");
        assert!(zh_sutra.matched_tools[0].reasons.iter().any(|r| r == "schema_enum:金刚经"));

        let unrelated = match_bound_miniapps_for_turn("你好，今天天气怎么样？", &apps);
        assert!(!unrelated.should_activate_miniapp_scene);
        assert!(!unrelated.requires_tool_grounded_response);
        assert!(unrelated.matched_apps.is_empty());
    }

    #[test]
    fn explicit_only_policy_requires_explicit_app_or_tool_reference() {
        let admin = BoundMiniAppContext {
            bot_username: "ops_bot".into(),
            short_name: "admin_panel".into(),
            title: "Ops Console".into(),
            manifest: Some(MiniAppCapabilityManifest {
                routing_policy: MiniAppRoutingPolicy::ExplicitOnly,
                tools: vec![MiniAppToolSpec {
                    name: "reboot_worker".into(),
                    input_schema: json!({ "type": "object", "properties": { "mode": { "type": "string", "enum": ["restart"] } } }),
                    ..MiniAppToolSpec::default()
                }],
                ..MiniAppCapabilityManifest::default()
            }),
            ..BoundMiniAppContext::default()
        };
        let implicit = match_bound_miniapps_for_turn("please restart now", &[admin.clone()]);
        assert!(!implicit.should_activate_miniapp_scene);

        let explicit = match_bound_miniapps_for_turn("open Ops Console and restart", &[admin]);
        assert!(explicit.should_activate_miniapp_scene);
        assert!(!explicit.requires_tool_grounded_response);
    }

    #[test]
    fn non_builtin_sutra_download_and_loop_prompt_matches_primary_domain_app() {
        let legacy_dharma = BoundMiniAppContext {
            bot_username: "fabushi_bot".into(),
            short_name: "fabushi".into(),
            title: "全球法布施".into(),
            description: "全球法布施与净心禅室".into(),
            is_verified_first_party: true,
            manifest: Some(MiniAppCapabilityManifest {
                routing_policy: MiniAppRoutingPolicy::PrimaryDomainSurface,
                domain_keywords: vec!["法布施".into(), "佛经".into()],
                tools: vec![MiniAppToolSpec {
                    name: "fabushi_send_dharma".into(),
                    title: "发起全球法布施".into(),
                    intents: vec!["发送金刚经".into(), "发送经文".into()],
                    examples: vec!["循环向全球发送法华经".into()],
                    ..MiniAppToolSpec::default()
                }],
                ..MiniAppCapabilityManifest::default()
            }),
            ..BoundMiniAppContext::default()
        };
        let prompt = "你网络上下载僧伽吒经，然后循环发送";
        let m_legacy = match_bound_miniapps_for_turn(prompt, &[coffee_app(), legacy_dharma.clone()]);
        assert!(m_legacy.should_activate_miniapp_scene);
        assert!(m_legacy.requires_tool_grounded_response);
        assert_eq!(m_legacy.matched_apps[0].short_name, "fabushi");
        assert_eq!(m_legacy.matched_tools[0].tool_name, "fabushi_send_dharma");

        // Rich manifest with split-word phrasing ("循环...发送") & later exact intent beats earlier partial.
        let mut rich_dharma = legacy_dharma;
        if let Some(m) = rich_dharma.manifest.as_mut() {
            m.domain_keywords.push("循环发送".into());
            m.tools[0].intents.push("循环发送".into());
        }
        let m_rich = match_bound_miniapps_for_turn(prompt, &[rich_dharma.clone()]);
        assert!(m_rich.should_activate_miniapp_scene);
        assert!(m_rich.requires_tool_grounded_response);
        assert!(m_rich.matched_tools[0].reasons.iter().any(|r| r == "intent:循环发送"));

        let m_split = match_bound_miniapps_for_turn("帮我把僧伽吒经循环向全球发送", &[rich_dharma.clone()]);
        assert!(m_split.should_activate_miniapp_scene);
        assert!(m_split.requires_tool_grounded_response);

        // Single-bigram false-positive guards must stay silent.
        assert!(!match_bound_miniapps_for_turn("帮我发送一封邮件给张三", &[rich_dharma.clone()]).should_activate_miniapp_scene);
        assert!(!match_bound_miniapps_for_turn("写一个 python for 循环", &[rich_dharma]).should_activate_miniapp_scene);
    }
}
