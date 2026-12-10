//! Canonical 128-dim deterministic text embedder, signed EMA vector math,
//! and multi-phrase CJK + ASCII interest topic extraction for Fabushi Moments & Feed.
//!
//! Pure Rust, zero external ML dependencies, deterministic across platforms, and safe
//! for offline Desktop execution as well as multi-tenant Server scoring.

use std::collections::HashSet;

use crate::feed::taste::is_low_signal_token;

/// Canonical embedding dimensionality shared across `UserInterestProfile`,
/// autonomous candidate value gating, and MMR diversity reranking.
pub const RECO_EMBED_DIM: usize = 128;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

const OPERATIONAL_NOISE_TOPICS: &[&str] = &[
    "任务状态",
    "排查经验",
    "状态检查",
    "运行状态",
    "调试记录",
    "工具状态",
    "发送状态",
    "循环开关",
    "发送任务",
    "启动超时",
    "在线版",
    "离线版",
    "工具调用",
    "网页工具",
    "状态轮询",
    "操作复盘",
    "踩坑记录",
    "小应用",
    "小程序",
    "status",
    "debug",
    "debugging",
    "timeout",
    "retry",
    "retries",
    "polling",
    "poll",
    "tool_call",
    "webmcp",
    "miniapp",
    "online_web",
    "app_id",
    "success",
    "failed",
    "error",
    "errors",
    "log",
    "logs",
    "state",
    "switch",
    "loop",
    "staged",
    "staging",
];

/// Computes a deterministic 128-dim L2-normalized embedding from CJK unigrams/bigrams/trigrams
/// and ASCII words + character 3-grams using signed feature hashing.
pub fn embed_text_128(text: &str) -> [f32; RECO_EMBED_DIM] {
    let mut acc = [0.0f32; RECO_EMBED_DIM];
    let mut ascii_buf = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if !cjk_run.is_empty() {
                accumulate_cjk_run(&cjk_run, &mut acc);
                cjk_run.clear();
            }
            ascii_buf.push(ch);
        } else if is_cjk(ch) {
            if !ascii_buf.is_empty() {
                accumulate_ascii_token(&ascii_buf, &mut acc);
                ascii_buf.clear();
            }
            cjk_run.push(ch);
        } else {
            if !ascii_buf.is_empty() {
                accumulate_ascii_token(&ascii_buf, &mut acc);
                ascii_buf.clear();
            }
            if !cjk_run.is_empty() {
                accumulate_cjk_run(&cjk_run, &mut acc);
                cjk_run.clear();
            }
        }
    }
    if !ascii_buf.is_empty() {
        accumulate_ascii_token(&ascii_buf, &mut acc);
    }
    if !cjk_run.is_empty() {
        accumulate_cjk_run(&cjk_run, &mut acc);
    }

    normalize_l2_128(&mut acc);
    acc
}

/// Computes cosine similarity in `[-1.0, 1.0]` between two 128-dim vectors.
/// Returns `0.0` if either vector is zero-norm.
pub fn cosine_128(a: &[f32; RECO_EMBED_DIM], b: &[f32; RECO_EMBED_DIM]) -> f32 {
    let mut dot = 0.0f32;
    let mut norm_a = 0.0f32;
    let mut norm_b = 0.0f32;
    for i in 0..RECO_EMBED_DIM {
        let ai = a[i];
        let bi = b[i];
        dot += ai * bi;
        norm_a += ai * ai;
        norm_b += bi * bi;
    }
    if norm_a <= 1e-12 || norm_b <= 1e-12 {
        return 0.0;
    }
    (dot / (norm_a.sqrt() * norm_b.sqrt())).clamp(-1.0, 1.0)
}

/// Returns `true` when `v` has non-trivial L2 magnitude.
pub fn is_nonzero_vec_128(v: &[f32; RECO_EMBED_DIM]) -> bool {
    v.iter().map(|x| x * x).sum::<f32>() > 1e-10
}

/// Updates `base` with `item` using signed Exponential Moving Average (EMA).
///
/// - Positive `alpha` pulls `base` toward `item` (positive interest signal).
/// - Negative `alpha` pushes `base` away from `item` (negative repulsion signal).
/// - When `base` is zero and `alpha > 0`, initializes directly to normalized `item`.
pub fn blend_signed_ema_128(
    base: &[f32; RECO_EMBED_DIM],
    item: &[f32; RECO_EMBED_DIM],
    alpha: f32,
) -> [f32; RECO_EMBED_DIM] {
    if !is_nonzero_vec_128(item) || !alpha.is_finite() || alpha.abs() <= 1e-6 {
        return *base;
    }
    let clamped = alpha.clamp(-0.5, 0.5);
    let base_nonzero = is_nonzero_vec_128(base);
    if !base_nonzero {
        if clamped > 0.0 {
            let mut init = *item;
            normalize_l2_128(&mut init);
            return init;
        }
        return *base;
    }
    let keep = 1.0 - clamped.abs();
    let mut out = [0.0f32; RECO_EMBED_DIM];
    for i in 0..RECO_EMBED_DIM {
        out[i] = keep * base[i] + clamped * item[i];
    }
    normalize_l2_128(&mut out);
    out
}

/// Decays a vector toward zero using exponential half-life `half_life_ms`, preserving direction
/// for cosine similarity while attenuating magnitude when blended with fresh signals.
pub fn exp_decay_factor(elapsed_ms: i64, half_life_ms: i64) -> f32 {
    if elapsed_ms <= 0 || half_life_ms <= 0 {
        return 1.0;
    }
    let ratio = (elapsed_ms as f64) / (half_life_ms as f64);
    (0.5f64.powf(ratio)).clamp(0.0, 1.0) as f32
}

/// Normalizes a candidate topic label into a canonical key, rejecting noise/stopwords/plumbing.
pub fn normalize_topic_key(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_start_matches('#')
        .trim_matches(|c: char| matches!(c, '「' | '」' | '《' | '》' | '"' | '\'' | '`' | ',' | '.'))
        .trim();
    if cleaned.is_empty() {
        return None;
    }
    let truncated: String = cleaned.chars().take(40).collect();
    if is_low_signal_token(&truncated) {
        return None;
    }
    let lower = truncated.to_ascii_lowercase();
    if is_operational_noise_topic(&lower) {
        return None;
    }
    Some(lower)
}

/// Returns `true` when `topic_lower` is an operational debugging / status-polling noise tag.
pub fn is_operational_noise_topic(topic_lower: &str) -> bool {
    let t = topic_lower.trim();
    OPERATIONAL_NOISE_TOPICS.contains(&t)
        || t.starts_with("webmcp")
        || t.starts_with("miniapp__")
        || t.ends_with("_status")
        || t.ends_with("状态")
        || t.ends_with("排查")
}

/// Extracts clean, deduplicated CJK + ASCII interest topics from explicit `tags` and `text`,
/// prioritizing explicit tags and filtering stopwords and internal operational noise.
pub fn extract_interest_topics(text: &str, tags: &[String], max_topics: usize) -> Vec<String> {
    if max_topics == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(max_topics.min(16));
    let mut seen = HashSet::new();

    for raw_tag in tags {
        if out.len() >= max_topics {
            return out;
        }
        if let Some(norm) = normalize_topic_key(raw_tag) {
            if seen.insert(norm.clone()) {
                out.push(norm);
            }
        }
    }

    let mut ascii_buf = String::new();
    let mut cjk_buf = String::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if buf.is_empty() || out.len() >= max_topics {
            buf.clear();
            return;
        }
        let parts = split_camel_snake_kebab(buf);
        let full = buf.to_ascii_lowercase();
        buf.clear();
        if let Some(norm) = normalize_topic_key(&full) {
            if seen.insert(norm.clone()) && out.len() < max_topics {
                out.push(norm);
            }
        }
        if parts.len() > 1 {
            for part in parts {
                if out.len() >= max_topics {
                    break;
                }
                if let Some(norm) = normalize_topic_key(&part) {
                    if seen.insert(norm.clone()) {
                        out.push(norm);
                    }
                }
            }
        }
    };

    let flush_cjk = |buf: &mut String, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if buf.is_empty() || out.len() >= max_topics {
            buf.clear();
            return;
        }
        let chars: Vec<char> = buf.chars().collect();
        buf.clear();
        if chars.len() < 2 {
            return;
        }
        // Emit primary 2..=6 char phrase; for longer runs also extract clean 2..=4 char anchor.
        let primary: String = chars.iter().take(6).collect();
        if let Some(norm) = normalize_topic_key(&primary) {
            if seen.insert(norm.clone()) && out.len() < max_topics {
                out.push(norm);
            }
        } else if chars.len() >= 4 {
            let head: String = chars.iter().take(4).collect();
            if let Some(norm) = normalize_topic_key(&head) {
                if seen.insert(norm.clone()) && out.len() < max_topics {
                    out.push(norm);
                }
            }
        }
    };

    for word in text.split_whitespace() {
        if word.starts_with("http://")
            || word.starts_with("https://")
            || word.starts_with("fabushi://")
        {
            continue;
        }
        for ch in word.chars() {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                flush_cjk(&mut cjk_buf, &mut out, &mut seen);
                ascii_buf.push(ch);
            } else if is_cjk(ch) {
                flush_ascii(&mut ascii_buf, &mut out, &mut seen);
                if is_cjk_clause_splitter(ch) {
                    flush_cjk(&mut cjk_buf, &mut out, &mut seen);
                } else {
                    cjk_buf.push(ch);
                }
            } else {
                flush_ascii(&mut ascii_buf, &mut out, &mut seen);
                flush_cjk(&mut cjk_buf, &mut out, &mut seen);
            }
            if out.len() >= max_topics {
                return out;
            }
        }
        flush_ascii(&mut ascii_buf, &mut out, &mut seen);
        flush_cjk(&mut cjk_buf, &mut out, &mut seen);
        if out.len() >= max_topics {
            return out;
        }
    }
    flush_ascii(&mut ascii_buf, &mut out, &mut seen);
    flush_cjk(&mut cjk_buf, &mut out, &mut seen);
    out
}

/// Serializes a 128-dim vector into 512 little-endian bytes for compact SQLite BLOB storage.
pub fn vec_to_bytes_128(v: &[f32; RECO_EMBED_DIM]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(RECO_EMBED_DIM * 4);
    for &x in v {
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    bytes
}

/// Deserializes a little-endian BLOB back into a 128-dim vector (zero-filled if corrupt/short).
pub fn bytes_to_vec_128(bytes: &[u8]) -> [f32; RECO_EMBED_DIM] {
    let mut out = [0.0f32; RECO_EMBED_DIM];
    if bytes.len() != RECO_EMBED_DIM * 4 {
        return out;
    }
    for (i, chunk) in bytes.chunks_exact(4).enumerate() {
        let val = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        out[i] = if val.is_finite() { val } else { 0.0 };
    }
    out
}

fn accumulate_ascii_token(raw: &str, acc: &mut [f32; RECO_EMBED_DIM]) {
    let parts = split_camel_snake_kebab(raw);
    for part in parts {
        if part.len() < 2 {
            continue;
        }
        project_feature(part.as_bytes(), 1.0, acc);
        if part.len() >= 5 && part.len() <= 24 {
            let b = part.as_bytes();
            for win in b.windows(3) {
                project_feature_with_tag(b'3', win, 0.30, acc);
            }
        }
    }
}

fn accumulate_cjk_run(run: &[char], acc: &mut [f32; RECO_EMBED_DIM]) {
    let mut buf = [0u8; 16];
    for &ch in run {
        let encoded = ch.encode_utf8(&mut buf);
        project_feature_with_tag(b'1', encoded.as_bytes(), 0.65, acc);
    }
    for pair in run.windows(2) {
        let mut s = String::with_capacity(8);
        s.push(pair[0]);
        s.push(pair[1]);
        project_feature_with_tag(b'2', s.as_bytes(), 1.35, acc);
    }
    for tri in run.windows(3) {
        let mut s = String::with_capacity(12);
        s.push(tri[0]);
        s.push(tri[1]);
        s.push(tri[2]);
        project_feature_with_tag(b't', s.as_bytes(), 0.85, acc);
    }
}

fn split_camel_snake_kebab(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;

    for ch in raw.chars() {
        if ch == '_' || ch == '-' {
            if !cur.is_empty() {
                parts.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            prev_lower = false;
            continue;
        }
        if ch.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            parts.push(cur.to_ascii_lowercase());
            cur.clear();
        }
        prev_lower = ch.is_ascii_lowercase();
        cur.push(ch);
    }
    if !cur.is_empty() {
        parts.push(cur.to_ascii_lowercase());
    }
    parts
}

fn project_feature(bytes: &[u8], weight: f32, acc: &mut [f32; RECO_EMBED_DIM]) {
    project_feature_with_tag(b'w', bytes, weight, acc);
}

fn project_feature_with_tag(tag: u8, bytes: &[u8], weight: f32, acc: &mut [f32; RECO_EMBED_DIM]) {
    let h1 = fnv1a_64_tagged(tag, bytes, FNV_OFFSET_BASIS);
    let h2 = fnv1a_64_tagged(tag ^ 0x5A, bytes, 0x9e37_79b9_7f4a_7c15);
    let idx = (h1 as usize) & (RECO_EMBED_DIM - 1);
    let sign = if (h2 & 1) == 0 { 1.0f32 } else { -1.0f32 };
    acc[idx] += sign * weight;
}

fn fnv1a_64_tagged(tag: u8, bytes: &[u8], seed: u64) -> u64 {
    let mut h = seed ^ (tag as u64);
    h = h.wrapping_mul(FNV_PRIME);
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h
}

fn normalize_l2_128(v: &mut [f32; RECO_EMBED_DIM]) {
    let norm_sq: f32 = v.iter().map(|x| x * x).sum();
    if norm_sq <= 1e-12 {
        *v = [0.0f32; RECO_EMBED_DIM];
        return;
    }
    let inv = 1.0 / norm_sq.sqrt();
    for x in v.iter_mut() {
        *x *= inv;
    }
}

#[inline]
fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

#[inline]
fn is_cjk_clause_splitter(ch: char) -> bool {
    matches!(
        ch,
        '的' | '了' | '呢' | '吗' | '吧' | '呀' | '啊' | '哦' | '嘛' | '在' | '和' | '与' | '及' | '把' | '被' | '我' | '你' | '他' | '她'
    )
}
