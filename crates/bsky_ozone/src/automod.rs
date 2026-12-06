//! Pure-Rust ReDoS-safe AutoMod engine (`fabushi.automod.bot`) for `bsky_ozone`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use regex::{Regex, RegexBuilder};

use atproto_core::lexicon::fabushi_bot::CREATION_ITEM_COLLECTION;
use atproto_core::lexicon::tools_ozone::moderation::{ModEventView, OzoneSubject};
use atproto_core::syntax::Did;

/// Maximum NFA and DFA byte size for ReDoS-safe regex compilation (64 KiB).
pub const MAX_REGEX_SIZE_BYTES: usize = 64 * 1024;

/// Default 3-gram Jaccard similarity floor for duplicate spam detection.
pub const DUPLICATE_SPAM_JACCARD_THRESHOLD: f32 = 0.88;

/// Idle threshold (seconds) before pruning inactive flood rate-limit buckets.
pub const FLOOD_IDLE_EVICT_SECS: u64 = 120;

/// Maximum retained per-actor flood buckets before evicting idle entries.
pub const FLOOD_MAX_BUCKETS: usize = 10_000;

/// Canonical `modTool.name` attributed to automated community AutoMod actions.
pub const AUTOMOD_TOOL_NAME: &str = "fabushi.automod.bot";

/// Compiles a case-insensitive regex bounded to 64 KiB NFA and 64 KiB DFA to prevent ReDoS.
pub fn compile_bounded_regex(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(MAX_REGEX_SIZE_BYTES)
        .dfa_size_limit(MAX_REGEX_SIZE_BYTES)
        .build()
}

/// Action chosen by [`AutoModEngine::evaluate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoModAction {
    Allow,
    Label {
        label_vals: Vec<String>,
        comment: String,
    },
    Escalate {
        tags: Vec<String>,
        comment: String,
    },
    Takedown {
        comment: String,
    },
}

/// Declarative configuration for [`AutoModEngine`].
#[derive(Clone, Debug)]
pub struct AutoModConfig {
    pub bot_did: Option<Did>,
    pub blocked_keywords: Vec<String>,
    pub scam_regex_patterns: Vec<String>,
    pub max_urls_per_post: usize,
    pub duplicate_jaccard_threshold: f32,
    pub flood_refill_per_sec: f64,
    pub flood_burst_capacity: f64,
    pub duplicate_history_per_actor: usize,
    pub enabled: bool,
}

impl Default for AutoModConfig {
    fn default() -> Self {
        Self {
            bot_did: None,
            blocked_keywords: vec![
                "free crypto".to_owned(),
                "crypto scam".to_owned(),
                "seed phrase".to_owned(),
                "guaranteed profit".to_owned(),
                "free nitro".to_owned(),
                "steal-keys".to_owned(),
                "verify-wallet".to_owned(),
                "automod-test-spam".to_owned(),
                "免费领币".to_owned(),
                "刷单兼职".to_owned(),
            ],
            scam_regex_patterns: vec![
                r"\b(free\s+crypto|crypto\s+scam|guaranteed\s+profit|steal[-_\s]?keys?|seed\s+phrase|airdrop\s+claim|free\s+nitro|double\s+your\s+(btc|eth|crypto))\b"
                    .to_owned(),
                r"https?://[^\s]*(phishing|steal-keys|verify-wallet|claim-airdrop|seed-recovery)[^\s]*"
                    .to_owned(),
            ],
            max_urls_per_post: 3,
            duplicate_jaccard_threshold: DUPLICATE_SPAM_JACCARD_THRESHOLD,
            flood_refill_per_sec: 1.0,
            flood_burst_capacity: 5.0,
            duplicate_history_per_actor: 20,
            enabled: true,
        }
    }
}

/// Content input submitted to [`AutoModEngine`] for evaluation.
#[derive(Clone, Debug)]
pub struct AutoModInput {
    pub subject: OzoneSubject,
    pub author_did: Did,
    pub text: String,
    pub collection: Option<String>,
    pub record_json: Option<serde_json::Value>,
    pub created_at_ms: i64,
}

/// Evaluation verdict produced by [`AutoModEngine`].
#[derive(Clone, Debug)]
pub struct AutoModDecision {
    pub action: AutoModAction,
    pub rule: Option<String>,
    pub confidence: f32,
    pub reasons: Vec<String>,
    pub emitted_event: Option<ModEventView>,
}

struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

struct AutoModState {
    flood_buckets: HashMap<String, TokenBucket>,
    recent_bodies: HashMap<String, VecDeque<String>>,
}

/// Stateful ReDoS-safe AutoMod evaluator with memory-bounded flood & duplicate tracking.
pub struct AutoModEngine {
    config: AutoModConfig,
    compiled_regexes: Vec<(String, Regex)>,
    state: Mutex<AutoModState>,
}

impl AutoModEngine {
    /// Builds an [`AutoModEngine`], compiling all configured regexes under strict 64 KiB limits.
    ///
    /// Invalid or oversized ReDoS patterns are safely rejected and logged rather than panicking.
    pub fn new(config: AutoModConfig) -> Self {
        let mut compiled_regexes = Vec::new();
        for pat in &config.scam_regex_patterns {
            match compile_bounded_regex(pat) {
                Ok(re) => compiled_regexes.push((pat.clone(), re)),
                Err(err) => {
                    tracing::warn!(
                        pattern = pat.as_str(),
                        error = %err,
                        "bsky_ozone automod rejected unsafe/invalid regex pattern"
                    );
                }
            }
        }
        Self {
            config,
            compiled_regexes,
            state: Mutex::new(AutoModState {
                flood_buckets: HashMap::new(),
                recent_bodies: HashMap::new(),
            }),
        }
    }

    /// Returns the active [`AutoModConfig`].
    pub fn config(&self) -> &AutoModConfig {
        &self.config
    }

    /// Evaluates `input` against XSS/bidi creation safety, scam/phishing keywords & regexes,
    /// excessive links, 3-gram Jaccard duplicate spam, and token-bucket flood limits.
    pub fn evaluate(&self, input: &AutoModInput) -> AutoModDecision {
        if !self.config.enabled {
            return AutoModDecision {
                action: AutoModAction::Allow,
                rule: None,
                confidence: 0.0,
                reasons: Vec::new(),
                emitted_event: None,
            };
        }

        let mut reasons = Vec::new();

        // 1. Creation / post XSS, bidi-override, and dangerous URL scheme check.
        let is_creation = input.collection.as_deref() == Some(CREATION_ITEM_COLLECTION);
        if contains_xss_pattern(&input.text) {
            reasons.push("xss_or_bidi_script_pattern_in_text".to_owned());
        }
        if let Some(rec) = &input.record_json
            && let Some(reason) = check_safe_json_value(rec)
        {
            reasons.push(reason);
        }
        if !reasons.is_empty() {
            let mut tags = vec!["xss-detected".to_owned(), "safety-review".to_owned()];
            if is_creation {
                tags.push("creation-pending-review".to_owned());
            }
            return AutoModDecision {
                action: AutoModAction::Escalate {
                    tags,
                    comment: format!("AutoMod escalated unsafe payload: {}", reasons.join("; ")),
                },
                rule: Some("creation_xss_sanitizer".to_owned()),
                confidence: 0.98,
                reasons,
                emitted_event: None,
            };
        }

        // 2. Scam/phishing bounded regex check.
        for (pat, re) in &self.compiled_regexes {
            if re.is_match(&input.text) {
                reasons.push(format!("regex_match:{pat}"));
                return AutoModDecision {
                    action: AutoModAction::Label {
                        label_vals: vec!["spam".to_owned()],
                        comment: "AutoMod flagged scam/phishing pattern".to_owned(),
                    },
                    rule: Some("scam_phishing_regex".to_owned()),
                    confidence: 0.95,
                    reasons,
                    emitted_event: None,
                };
            }
        }

        // 3. Keyword match (ASCII word boundaries / CJK substring).
        for kw in &self.config.blocked_keywords {
            if contains_keyword(&input.text, kw) {
                reasons.push(format!("keyword_match:{kw}"));
                return AutoModDecision {
                    action: AutoModAction::Label {
                        label_vals: vec!["spam".to_owned()],
                        comment: format!("AutoMod flagged blocked keyword '{kw}'"),
                    },
                    rule: Some("blocked_keyword".to_owned()),
                    confidence: 0.92,
                    reasons,
                    emitted_event: None,
                };
            }
        }

        // 4. Excessive URL count heuristic.
        let urls = extract_urls(&input.text);
        if urls.len() > self.config.max_urls_per_post {
            reasons.push(format!(
                "excessive_links:{} > {}",
                urls.len(),
                self.config.max_urls_per_post
            ));
            return AutoModDecision {
                action: AutoModAction::Label {
                    label_vals: vec!["spam".to_owned()],
                    comment: format!("AutoMod flagged {} URLs in single post", urls.len()),
                },
                rule: Some("excessive_links".to_owned()),
                confidence: 0.86,
                reasons,
                emitted_event: None,
            };
        }

        // 5. Stateful 3-gram Jaccard duplicate spam & memory-bounded token-bucket flood guard.
        let (is_duplicate, best_sim, is_flooding) = self.check_stateful_guards(
            input.author_did.as_str(),
            &input.text,
            Instant::now(),
        );

        if is_duplicate {
            reasons.push(format!("duplicate_spam_jaccard:{best_sim:.3}"));
            return AutoModDecision {
                action: AutoModAction::Label {
                    label_vals: vec!["spam".to_owned()],
                    comment: format!(
                        "AutoMod detected duplicate spam (3-gram Jaccard {best_sim:.2})"
                    ),
                },
                rule: Some("duplicate_trigram_jaccard".to_owned()),
                confidence: best_sim.clamp(0.88, 0.99),
                reasons,
                emitted_event: None,
            };
        }

        if is_flooding {
            reasons.push("actor_flood_burst_exceeded".to_owned());
            return AutoModDecision {
                action: AutoModAction::Escalate {
                    tags: vec!["flood-rate-limit".to_owned()],
                    comment: "AutoMod detected high-rate posting burst".to_owned(),
                },
                rule: Some("flood_token_bucket".to_owned()),
                confidence: 0.85,
                reasons,
                emitted_event: None,
            };
        }

        AutoModDecision {
            action: AutoModAction::Allow,
            rule: None,
            confidence: 0.0,
            reasons,
            emitted_event: None,
        }
    }

    fn check_stateful_guards(
        &self,
        actor_key: &str,
        text: &str,
        now: Instant,
    ) -> (bool, f32, bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());

        // Memory-bounded flood bucket pruning.
        if st.flood_buckets.len() > FLOOD_MAX_BUCKETS {
            let cutoff = Duration::from_secs(FLOOD_IDLE_EVICT_SECS);
            st.flood_buckets
                .retain(|_, b| now.saturating_duration_since(b.last_refill) < cutoff);
        }

        let bucket = st
            .flood_buckets
            .entry(actor_key.to_owned())
            .or_insert_with(|| TokenBucket {
                tokens: self.config.flood_burst_capacity,
                last_refill: now,
            });
        let elapsed = now.saturating_duration_since(bucket.last_refill).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.config.flood_refill_per_sec)
            .min(self.config.flood_burst_capacity);
        bucket.last_refill = now;
        let is_flooding = if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            false
        } else {
            true
        };

        // Bounded recent-bodies ring buffer for 3-gram Jaccard duplicate check.
        if st.recent_bodies.len() > FLOOD_MAX_BUCKETS {
            st.recent_bodies.clear();
        }
        let trimmed = text.trim();
        let mut best_sim = 0.0_f32;
        if !trimmed.is_empty() {
            let history = st
                .recent_bodies
                .entry(actor_key.to_owned())
                .or_default();
            for prev in history.iter() {
                let sim = trigram_jaccard_similarity(trimmed, prev);
                if sim > best_sim {
                    best_sim = sim;
                }
            }
            history.push_back(trimmed.to_owned());
            let max_hist = self.config.duplicate_history_per_actor.max(1);
            while history.len() > max_hist {
                history.pop_front();
            }
        }

        let is_duplicate = best_sim >= self.config.duplicate_jaccard_threshold;
        (is_duplicate, best_sim, is_flooding)
    }
}

/// Matches a keyword case-insensitively using ASCII word boundaries for ASCII keywords and
/// direct substring matching for CJK / non-ASCII keywords.
pub fn contains_keyword(haystack: &str, keyword: &str) -> bool {
    let kw = keyword.trim().to_lowercase();
    if kw.is_empty() {
        return false;
    }
    let hay = haystack.to_lowercase();
    if !kw.is_ascii() {
        return hay.contains(&kw);
    }
    let bytes = hay.as_bytes();
    let kw_bytes = kw.as_bytes();
    let mut start = 0;
    while let Some(pos) = hay[start..].find(&kw) {
        let abs = start + pos;
        let left_ok = abs == 0 || !is_ascii_word_byte(bytes[abs - 1]);
        let right_idx = abs + kw_bytes.len();
        let right_ok = right_idx >= bytes.len() || !is_ascii_word_byte(bytes[right_idx]);
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
        if start >= hay.len() {
            break;
        }
    }
    false
}

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Computes normalized 3-gram Jaccard similarity (`0.0..=1.0`) for duplicate/echo spam detection.
pub fn trigram_jaccard_similarity(a: &str, b: &str) -> f32 {
    let norm = |s: &str| -> Vec<char> {
        s.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || c.is_whitespace())
            .collect()
    };
    let ca = norm(a);
    let cb = norm(b);
    if ca.is_empty() || cb.is_empty() {
        return 0.0;
    }
    if ca == cb {
        return 1.0;
    }
    if ca.len() < 3 || cb.len() < 3 {
        return 0.0;
    }
    let sa: HashSet<[char; 3]> = ca.windows(3).map(|w| [w[0], w[1], w[2]]).collect();
    let sb: HashSet<[char; 3]> = cb.windows(3).map(|w| [w[0], w[1], w[2]]).collect();
    let union = sa.union(&sb).count();
    if union == 0 {
        return 0.0;
    }
    let inter = sa.intersection(&sb).count();
    inter as f32 / union as f32
}

fn is_invisible_bidi_or_zw(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Detects `<script`, `javascript:`, and `vbscript:` payloads even when obfuscated with
/// control characters or invisible Unicode bidi/zero-width characters.
pub fn contains_xss_pattern(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if lower.contains("<script")
        || lower.contains("javascript:")
        || lower.contains("vbscript:")
    {
        return true;
    }
    let stripped: String = value
        .chars()
        .filter(|c| !c.is_control() && !is_invisible_bidi_or_zw(*c))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    stripped.contains("<script")
        || stripped.contains("javascript:")
        || stripped.contains("vbscript:")
}

/// Returns `true` if a URL contains control chars or Unicode bidi override chars.
pub fn has_disallowed_url_chars(url: &str) -> bool {
    url.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
    })
}

/// Recursively inspects an arbitrary JSON record (e.g. `app.fabushi.creation.item`) for XSS/bidi payloads.
pub fn check_safe_json_value(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) => {
            if contains_xss_pattern(s) {
                return Some("xss_pattern_in_record_json".to_owned());
            }
            if (s.starts_with("http://") || s.starts_with("https://"))
                && has_disallowed_url_chars(s)
            {
                return Some("bidi_or_control_chars_in_url".to_owned());
            }
            None
        }
        serde_json::Value::Array(arr) => arr.iter().find_map(check_safe_json_value),
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                if contains_xss_pattern(k) {
                    return Some("xss_pattern_in_record_key".to_owned());
                }
                if k.to_ascii_lowercase().contains("url")
                    && let Some(s) = v.as_str()
                    && !s.is_empty()
                {
                    let trimmed = s.trim().to_ascii_lowercase();
                    if !(trimmed.starts_with("https://")
                        || trimmed.starts_with("http://")
                        || trimmed.starts_with("data:image/png;")
                        || trimmed.starts_with("data:image/jpeg;")
                        || trimmed.starts_with("data:image/webp;"))
                    {
                        return Some(format!("unsafe_url_scheme_in_field:{k}"));
                    }
                    if has_disallowed_url_chars(s) {
                        return Some(format!("disallowed_url_chars_in_field:{k}"));
                    }
                }
                if let Some(err) = check_safe_json_value(v) {
                    return Some(err);
                }
            }
            None
        }
        _ => None,
    }
}

/// Extracts `http://` and `https://` URLs from text for link-cap heuristics.
pub fn extract_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &text[i..];
        let is_url = rem.starts_with("https://") || rem.starts_with("http://");
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if is_url && prev_ok {
            let mut end = i;
            for (off, ch) in rem.char_indices() {
                if !ch.is_ascii()
                    || ch.is_whitespace()
                    || ch.is_control()
                    || matches!(ch, '<' | '>' | '"')
                {
                    break;
                }
                end = i + off + ch.len_utf8();
            }
            let raw = text[i..end].trim_end_matches(['.', ',', ')', ']', ';', '!', '?']);
            if !raw.is_empty() {
                urls.push(raw.to_owned());
            }
            i = end.max(i + 1);
        } else {
            let ch_len = rem.chars().next().map_or(1, char::len_utf8);
            i += ch_len;
        }
    }
    urls
}
