//! OpenBot-aligned post-update "What's New" release notes model, persistence,
//! GitHub Releases Markdown parser, and multi-source loader.
//!
//! Reference architecture: `nightly-labs/openbot`:
//! - `packages/ui/src/features/updates/whats-new.ts`
//! - `src/renderer/src/features/updates/whats-new-history.ts`
//! - `src/renderer/src/features/updates/whats-new-context.tsx`

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::app::updater::{
    compare_semver, file_url_to_path, is_newer_version, normalize_version_string,
    send_metadata_get, UpdaterNetworkOptions,
};

pub const DEFAULT_GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/bhrumom/gpui-telegram/releases?per_page=20";
pub const DEFAULT_CHANGELOG_URL: &str =
    "https://github.com/bhrumom/gpui-telegram/releases";
pub const WHATS_NEW_STATE_FILE: &str = "whats-new-state-v1.json";
pub const WHATS_NEW_SCHEMA_VERSION: u32 = 1;
/// Matches OpenBot's `OPEN_FIX_LIMIT` in `WhatsNewDialog.tsx`.
pub const OPEN_FIX_LIMIT: usize = 3;

const BUNDLED_WHATS_NEW_JSON: &str = include_str!("../../assets/whats_new_releases.json");

static WHATS_NEW_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Canonical OpenBot What's New change categories, rendered in `Added -> Changed -> Fixed` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WhatsNewGroupType {
    #[serde(alias = "new")]
    Added,
    #[serde(alias = "improved")]
    Changed,
    Fixed,
}

impl WhatsNewGroupType {
    pub const ORDER: [Self; 3] = [Self::Added, Self::Changed, Self::Fixed];

    pub fn localized_label(self, is_chinese: bool) -> &'static str {
        match (self, is_chinese) {
            (Self::Added, true) => "新增",
            (Self::Added, false) => "NEW",
            (Self::Changed, true) => "改进",
            (Self::Changed, false) => "IMPROVED",
            (Self::Fixed, true) => "修复",
            (Self::Fixed, false) => "FIXED",
        }
    }
}

/// Categorized list of release note items for a single group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsNewGroup {
    #[serde(rename = "type")]
    pub kind: WhatsNewGroupType,
    #[serde(default)]
    pub items: Vec<String>,
}

/// Structured release notes entry for a single application version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsNewRelease {
    pub version: String,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub notices: Vec<String>,
    #[serde(default)]
    pub groups: Vec<WhatsNewGroup>,
    #[serde(default)]
    pub url: Option<String>,
}

impl WhatsNewRelease {
    pub fn is_empty(&self) -> bool {
        self.notices.is_empty() && self.groups.iter().all(|g| g.items.is_empty())
    }
}

/// Observable loading state for the What's New dialog body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhatsNewNotes {
    Loading,
    Failed,
    Ready(Vec<WhatsNewRelease>),
}

/// Merged notices and grouped highlights across one or more release versions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhatsNewSummary {
    pub notices: Vec<String>,
    pub groups: Vec<WhatsNewGroup>,
}

impl WhatsNewSummary {
    pub fn is_empty(&self) -> bool {
        self.notices.is_empty() && self.groups.is_empty()
    }
}

/// Headline + optional muted detail split for each bullet item (`whatsNewEntry`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsNewEntry {
    pub headline: String,
    pub detail: String,
}

/// One-click updater handoff metadata persisted immediately before relaunching into the new version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingUpdateHandoff {
    pub from_version: String,
    pub target_version: String,
    #[serde(default)]
    pub release_notes: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
}

/// Atomic on-disk state stored in `<preferences_dir>/whats-new-state-v1.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsNewPersistedState {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub last_seen_version: Option<String>,
    #[serde(default)]
    pub pending_handoff: Option<PendingUpdateHandoff>,
}

fn default_schema_version() -> u32 {
    WHATS_NEW_SCHEMA_VERSION
}

impl Default for WhatsNewPersistedState {
    fn default() -> Self {
        Self {
            schema_version: WHATS_NEW_SCHEMA_VERSION,
            last_seen_version: None,
            pending_handoff: None,
        }
    }
}

/// Startup decision produced by comparing persisted version history against `CURRENT_APP_VERSION`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhatsNewStartupDecision {
    /// Fresh installation: silently recorded `current_version`, no modal should open.
    FirstInstallClaimed,
    /// User already saw `current_version` (or newer), no modal should open.
    AlreadySeen,
    /// App was upgraded and restarted: automatically load release notes and open the modal.
    ShowAfterUpdate {
        current_version: String,
        previous_version: Option<String>,
        handoff_fallback: Option<PendingUpdateHandoff>,
    },
}

/// Returns a clean `MAJOR.MINOR.PATCH` (or normalized semver) release version if valid.
pub fn sanitize_release_version(raw: &str) -> Option<String> {
    let norm = normalize_version_string(raw);
    if norm.is_empty() {
        return None;
    }
    let core = norm.split('-').next().unwrap_or("");
    let mut parts = core.split('.');
    let _maj = parts.next()?.parse::<u64>().ok()?;
    let _min = parts.next()?.parse::<u64>().ok()?;
    let _pat = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(norm)
}

/// Filters and sorts releases matching OpenBot's `selectWhatsNewReleases(releases, current, previous)`.
///
/// - When `previous` is `Some(prev)` and `current > prev`, includes every release in `(prev, current]`
///   sorted newest-first.
/// - When `previous` is `None`, includes releases matching `current`.
pub fn select_whats_new_releases(
    releases: &[WhatsNewRelease],
    current: &str,
    previous: Option<&str>,
) -> Vec<WhatsNewRelease> {
    let Some(curr) = sanitize_release_version(current) else {
        return Vec::new();
    };
    let prev_valid = previous
        .and_then(sanitize_release_version)
        .filter(|p| is_newer_version(p, &curr));

    let mut matched: Vec<WhatsNewRelease> = releases
        .iter()
        .filter(|rel| {
            let Some(rel_ver) = sanitize_release_version(&rel.version) else {
                return false;
            };
            match prev_valid.as_deref() {
                None => compare_semver(&rel_ver, &curr) == Ordering::Equal,
                Some(prev) => {
                    compare_semver(&rel_ver, prev) == Ordering::Greater
                        && compare_semver(&rel_ver, &curr) != Ordering::Greater
                }
            }
        })
        .cloned()
        .collect();

    matched.sort_by(|a, b| compare_semver(&b.version, &a.version));
    matched
}

/// Merges notices and categorized items across all selected releases in canonical group order.
pub fn summarize_whats_new(releases: &[WhatsNewRelease]) -> WhatsNewSummary {
    let mut notices = Vec::new();
    let mut seen_notices = HashSet::new();
    for rel in releases {
        for n in &rel.notices {
            let trimmed = n.trim();
            if !trimmed.is_empty() && seen_notices.insert(trimmed.to_string()) {
                notices.push(trimmed.to_string());
            }
        }
    }

    let mut groups = Vec::new();
    for kind in WhatsNewGroupType::ORDER {
        let mut items = Vec::new();
        let mut seen_items = HashSet::new();
        for rel in releases {
            for g in &rel.groups {
                if g.kind != kind {
                    continue;
                }
                for item in &g.items {
                    let trimmed = item.trim();
                    if !trimmed.is_empty() && seen_items.insert(trimmed.to_string()) {
                        items.push(trimmed.to_string());
                    }
                }
            }
        }
        if !items.is_empty() {
            groups.push(WhatsNewGroup { kind, items });
        }
    }

    WhatsNewSummary { notices, groups }
}

/// Splits a bullet item into a prominent `headline` and optional muted `detail`,
/// matching OpenBot's `whatsNewEntry` first-sentence behavior plus explicit `\n` breaks.
pub fn split_whats_new_entry(text: &str) -> WhatsNewEntry {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return WhatsNewEntry {
            headline: String::new(),
            detail: String::new(),
        };
    }

    if let Some((first, rest)) = trimmed.split_once('\n') {
        let h = first.trim();
        let d = rest
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !h.is_empty() && !d.is_empty() {
            return WhatsNewEntry {
                headline: h.to_string(),
                detail: d,
            };
        }
    }

    let chars: Vec<(usize, char)> = trimmed.char_indices().collect();
    for i in 0..chars.len() {
        let (byte_idx, ch) = chars[i];
        // CJK sentence boundary: `。`, `！`, `？`, optionally followed by closing quote.
        if matches!(ch, '。' | '！' | '？') {
            let mut split_idx = i + 1;
            if split_idx < chars.len() && matches!(chars[split_idx].1, '”' | '」' | '』' | '"' | '）' | ')') {
                split_idx += 1;
            }
            if split_idx < chars.len() {
                let end_byte = chars[split_idx].0;
                let headline = trimmed[..end_byte].trim();
                let detail = trimmed[end_byte..].trim();
                if !headline.is_empty() && !detail.is_empty() {
                    return WhatsNewEntry {
                        headline: headline.to_string(),
                        detail: detail.to_string(),
                    };
                }
            }
        }

        // Latin sentence boundary: `.`, `!`, `?` (not inside version numbers like `2.0.13` or decimals)
        // followed by whitespace and an uppercase letter, opening quote, or CJK character.
        if matches!(ch, '.' | '!' | '?') {
            // Skip version numbers / decimals like `v2.0.13` or `0.81.1`.
            if ch == '.'
                && i > 0
                && i + 1 < chars.len()
                && chars[i - 1].1.is_ascii_digit()
                && chars[i + 1].1.is_ascii_digit()
            {
                continue;
            }
            let mut end_idx = i + 1;
            if end_idx < chars.len() && matches!(chars[end_idx].1, '"' | '”' | '»' | ')') {
                end_idx += 1;
            }
            let mut ws_idx = end_idx;
            while ws_idx < chars.len() && chars[ws_idx].1.is_whitespace() {
                ws_idx += 1;
            }
            if ws_idx > end_idx && ws_idx < chars.len() {
                let next_ch = chars[ws_idx].1;
                let starts_sentence = next_ch.is_uppercase()
                    || is_cjk(next_ch)
                    || matches!(next_ch, '"' | '“' | '„' | '«' | '¿' | '¡' | '「' | '『')
                        && ws_idx + 1 < chars.len()
                        && (chars[ws_idx + 1].1.is_uppercase() || is_cjk(chars[ws_idx + 1].1));
                if starts_sentence {
                    let end_byte = chars[end_idx].0;
                    let detail_byte = chars[ws_idx].0;
                    let headline = trimmed[..end_byte].trim();
                    let detail = trimmed[detail_byte..].trim();
                    if !headline.is_empty() && !detail.is_empty() && byte_idx > 0 {
                        return WhatsNewEntry {
                            headline: headline.to_string(),
                            detail: detail.to_string(),
                        };
                    }
                }
            }
        }
    }

    WhatsNewEntry {
        headline: trimmed.to_string(),
        detail: String::new(),
    }
}

/// Formats an ISO `YYYY-MM-DD` (or RFC 3339 timestamp) release date into localized long style.
pub fn format_whats_new_date(date_raw: &str, is_chinese: bool) -> Option<String> {
    let trimmed = date_raw.trim();
    if trimmed.len() < 10 {
        return None;
    }
    let date_part = trimmed.get(..10)?;
    let mut parts = date_part.split('-');
    let year = parts.next()?.parse::<u32>().ok()?;
    let month = parts.next()?.parse::<u32>().ok()?;
    let day = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if is_chinese {
        Some(format!("{year}年{month}月{day}日"))
    } else {
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        Some(format!("{} {day}, {year}", MONTHS[(month - 1) as usize]))
    }
}

/// Formats the header subtitle line:
/// - `已从 2.0.12 更新到 2.0.13 · 2026年11月28日` / `Updated from 2.0.12 to 2.0.13 · November 28, 2026`
/// - `版本 2.0.13 · 2026年11月28日` / `Version 2.0.13 · November 28, 2026`
pub fn format_whats_new_version_line(
    version: &str,
    previous_version: Option<&str>,
    date_raw: Option<&str>,
    is_chinese: bool,
) -> String {
    let clean_ver = normalize_version_string(version);
    let base = match previous_version
        .map(normalize_version_string)
        .filter(|p| !p.is_empty() && p != &clean_ver)
    {
        Some(from) => {
            if is_chinese {
                format!("已从 {from} 更新到 {clean_ver}")
            } else {
                format!("Updated from {from} to {clean_ver}")
            }
        }
        None => {
            if is_chinese {
                format!("版本 {clean_ver}")
            } else {
                format!("Version {clean_ver}")
            }
        }
    };
    if let Some(date_str) = date_raw.and_then(|d| format_whats_new_date(d, is_chinese)) {
        format!("{base} · {date_str}")
    } else {
        base
    }
}

/// Reads persisted What's New state from `<preferences_dir>/whats-new-state-v1.json`.
pub fn read_whats_new_state(preferences_dir: &Path) -> WhatsNewPersistedState {
    let path = preferences_dir.join(WHATS_NEW_STATE_FILE);
    let Ok(raw) = fs::read_to_string(path) else {
        return WhatsNewPersistedState::default();
    };
    serde_json::from_str::<WhatsNewPersistedState>(&raw).unwrap_or_default()
}

/// Atomically writes `<preferences_dir>/whats-new-state-v1.json`.
pub fn save_whats_new_state(
    preferences_dir: &Path,
    state: &WhatsNewPersistedState,
) -> Result<(), String> {
    fs::create_dir_all(preferences_dir)
        .map_err(|e| format!("Failed to create preferences dir: {e}"))?;
    let target = preferences_dir.join(WHATS_NEW_STATE_FILE);
    let tmp = preferences_dir.join(format!(
        ".{WHATS_NEW_STATE_FILE}.tmp.{}.{}",
        std::process::id(),
        WHATS_NEW_TMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed)
    ));
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| format!("Failed serializing whats-new state: {e}"))?;

    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &target)?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed writing whats-new state: {e}"));
    }
    Ok(())
}

/// Records `from_version` and optional release notes immediately before the one-click updater restarts.
pub fn save_pending_update_handoff(
    preferences_dir: &Path,
    handoff: PendingUpdateHandoff,
) -> Result<(), String> {
    let mut state = read_whats_new_state(preferences_dir);
    let clean_from = normalize_version_string(&handoff.from_version);
    if !clean_from.is_empty() {
        let should_seed_last_seen = match state.last_seen_version.as_deref() {
            None => true,
            Some(existing) => is_newer_version(existing, &clean_from),
        };
        if should_seed_last_seen {
            state.last_seen_version = Some(clean_from.clone());
        }
    }
    state.pending_handoff = Some(PendingUpdateHandoff {
        from_version: clean_from,
        target_version: normalize_version_string(&handoff.target_version),
        release_notes: handoff.release_notes.filter(|s| !s.trim().is_empty()),
        published_at: handoff.published_at.filter(|s| !s.trim().is_empty()),
    });
    save_whats_new_state(preferences_dir, &state)
}

/// Claims `current_version` as seen (matching OpenBot `claimWhatsNewVersion`).
///
/// Returns `true` when `current_version` was newly claimed, or `false` if an equal or newer
/// version was already recorded.
pub fn claim_whats_new_version(preferences_dir: &Path, current_version: &str) -> bool {
    let Some(curr) = sanitize_release_version(current_version) else {
        return false;
    };
    let mut state = read_whats_new_state(preferences_dir);
    if let Some(saved) = state
        .last_seen_version
        .as_deref()
        .and_then(sanitize_release_version)
    {
        if compare_semver(&saved, &curr) != Ordering::Less {
            if state.pending_handoff.is_some() {
                state.pending_handoff = None;
                let _ = save_whats_new_state(preferences_dir, &state);
            }
            return false;
        }
    }
    state.last_seen_version = Some(curr);
    state.pending_handoff = None;
    save_whats_new_state(preferences_dir, &state).is_ok()
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn has_legacy_install_marker(preferences_dir: &Path) -> bool {
    preferences_dir.join("preferences.json").is_file() || preferences_dir.join("updates").is_dir()
}

/// Evaluates whether this app startup followed a version update and should show the What's New dialog.
pub fn evaluate_whats_new_startup(
    preferences_dir: &Path,
    current_version: &str,
) -> WhatsNewStartupDecision {
    let Some(curr) = sanitize_release_version(current_version) else {
        return WhatsNewStartupDecision::AlreadySeen;
    };

    if env_flag_enabled("FABUSHI_DISABLE_WHATS_NEW") {
        let _ = claim_whats_new_version(preferences_dir, &curr);
        return WhatsNewStartupDecision::AlreadySeen;
    }

    let mut state = read_whats_new_state(preferences_dir);

    if env_flag_enabled("FABUSHI_FORCE_WHATS_NEW") {
        let prev = state
            .pending_handoff
            .as_ref()
            .and_then(|h| sanitize_release_version(&h.from_version))
            .or_else(|| {
                state
                    .last_seen_version
                    .as_deref()
                    .and_then(sanitize_release_version)
            })
            .filter(|p| is_newer_version(p, &curr));
        return WhatsNewStartupDecision::ShowAfterUpdate {
            current_version: curr,
            previous_version: prev,
            handoff_fallback: state.pending_handoff,
        };
    }

    let last_seen = state
        .last_seen_version
        .as_deref()
        .and_then(sanitize_release_version);

    // If the user already saw this version (or a newer one), clear stale handoff and stay quiet.
    if let Some(ref seen) = last_seen {
        if compare_semver(seen, &curr) != Ordering::Less {
            if state.pending_handoff.is_some() {
                state.pending_handoff = None;
                let _ = save_whats_new_state(preferences_dir, &state);
            }
            return WhatsNewStartupDecision::AlreadySeen;
        }
    }

    // 1. Explicit handoff written by the one-click updater immediately before relaunch.
    if let Some(handoff) = state.pending_handoff.clone() {
        if let Some(from) = sanitize_release_version(&handoff.from_version) {
            if is_newer_version(&from, &curr) {
                return WhatsNewStartupDecision::ShowAfterUpdate {
                    current_version: curr,
                    previous_version: Some(from),
                    handoff_fallback: Some(handoff),
                };
            }
        }
    }

    // 2. Normal version upgrade detected from persisted `last_seen_version` (works for DMG/PKG/EXE upgrades too).
    if let Some(prev) = last_seen {
        if is_newer_version(&prev, &curr) {
            return WhatsNewStartupDecision::ShowAfterUpdate {
                current_version: curr,
                previous_version: Some(prev),
                handoff_fallback: None,
            };
        }
    }

    // 3. Upgrade from an older Fabushi release that pre-dated `whats-new-state-v1.json`.
    if has_legacy_install_marker(preferences_dir) {
        return WhatsNewStartupDecision::ShowAfterUpdate {
            current_version: curr,
            previous_version: None,
            handoff_fallback: None,
        };
    }

    // 4. Fresh installation: record current version silently without showing a modal.
    let _ = claim_whats_new_version(preferences_dir, &curr);
    WhatsNewStartupDecision::FirstInstallClaimed
}

// ---------------------------------------------------------------------------
// Bundled Catalog & Multi-Format Release Notes Parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct LocalizedReleaseBlock {
    #[serde(default)]
    notices: Vec<String>,
    #[serde(default)]
    groups: Vec<WhatsNewGroup>,
}

#[derive(Debug, Deserialize)]
struct BundledLocalizedReleaseDto {
    version: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    zh: Option<LocalizedReleaseBlock>,
    #[serde(default)]
    en: Option<LocalizedReleaseBlock>,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseItemDto {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    draft: bool,
}

/// Loads the compile-time bundled bilingual release catalog in the requested locale.
pub fn bundled_whats_new_releases(is_chinese: bool) -> Vec<WhatsNewRelease> {
    parse_bundled_localized_json(BUNDLED_WHATS_NEW_JSON, is_chinese).unwrap_or_default()
}

fn parse_bundled_localized_json(
    raw: &str,
    is_chinese: bool,
) -> Result<Vec<WhatsNewRelease>, String> {
    let entries: Vec<BundledLocalizedReleaseDto> =
        serde_json::from_str(raw).map_err(|e| format!("Invalid bundled whats-new JSON: {e}"))?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(ver) = sanitize_release_version(&entry.version) else {
            continue;
        };
        let block = if is_chinese {
            entry.zh.or(entry.en)
        } else {
            entry.en.or(entry.zh)
        };
        let Some(block) = block else {
            continue;
        };
        out.push(WhatsNewRelease {
            version: ver,
            date: extract_iso_date(&entry.date).unwrap_or_default(),
            notices: block.notices,
            groups: block.groups,
            url: entry.url,
        });
    }
    Ok(out)
}

fn extract_iso_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() >= 10 {
        let candidate = trimmed.get(..10)?;
        let mut parts = candidate.split('-');
        let y = parts.next()?.parse::<u32>().ok()?;
        let m = parts.next()?.parse::<u32>().ok()?;
        let d = parts.next()?.parse::<u32>().ok()?;
        if parts.next().is_none() && (1970..=9999).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
            return Some(candidate.to_string());
        }
    }
    None
}

fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{AC00}'..='\u{D7AF}'
    )
}

fn cjk_char_count(text: &str) -> usize {
    text.chars().filter(|&c| is_cjk(c)).count()
}

fn latin_char_count(text: &str) -> usize {
    text.chars().filter(|c| c.is_ascii_alphabetic()).count()
}

fn is_stub_release_notes(body: &str) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.lines().count() == 1
        && trimmed.starts_with("Fabushi Desktop v")
        && (trimmed.contains("(macOS") || trimmed.contains("(Windows") || trimmed.contains("(Linux"))
    {
        return true;
    }
    false
}

fn is_boilerplate_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    lower.starts_with("**full changelog**")
        || lower.starts_with("full changelog:")
        || lower.starts_with("> **installers & binaries**")
        || lower.starts_with("> **installers and binaries**")
        || lower.starts_with("installers & binaries:")
        || lower.starts_with("new contributors")
}

fn is_horizontal_rule(line: &str) -> bool {
    let t = line.trim();
    if t.len() < 3 {
        return false;
    }
    let first = t.chars().next().unwrap_or(' ');
    matches!(first, '-' | '*' | '_') && t.chars().all(|c| c == first || c.is_whitespace())
}

fn select_bilingual_markdown_section<'a>(body: &'a str, is_chinese: bool) -> &'a str {
    let mut sections: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    let mut offset = 0usize;
    for line in body.split_inclusive('\n') {
        if is_horizontal_rule(line) {
            if offset > start {
                sections.push((start, offset));
            }
            start = offset + line.len();
        }
        offset += line.len();
    }
    if start < body.len() {
        sections.push((start, body.len()));
    }
    if sections.len() < 2 {
        return body;
    }
    let non_empty: Vec<&str> = sections
        .into_iter()
        .map(|(s, e)| body[s..e].trim())
        .filter(|sec| !sec.is_empty() && !sec.lines().all(is_boilerplate_line))
        .collect();
    if non_empty.len() < 2 {
        return body;
    }
    let zh_sec = non_empty.iter().copied().find(|s| cjk_char_count(s) >= 12);
    let en_sec = non_empty
        .iter()
        .copied()
        .find(|s| cjk_char_count(s) <= 4 && latin_char_count(s) >= 30);
    match (zh_sec, en_sec) {
        (Some(zh), Some(en)) => {
            if is_chinese {
                zh
            } else {
                en
            }
        }
        _ => body,
    }
}

/// Strips inline Markdown markup (`**bold**`, `` `code` ``, `[text](url)`, leading `#`) cleanly.
pub fn strip_inline_markdown(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        // Markdown link: `[label](url)` -> `label`
        if chars[i] == '[' {
            if let Some(close_bracket) = chars[i + 1..].iter().position(|&c| c == ']') {
                let bracket_end = i + 1 + close_bracket;
                if bracket_end + 1 < chars.len() && chars[bracket_end + 1] == '(' {
                    if let Some(close_paren) =
                        chars[bracket_end + 2..].iter().position(|&c| c == ')')
                    {
                        for &c in &chars[i + 1..bracket_end] {
                            if !matches!(c, '`' | '*') {
                                out.push(c);
                            }
                        }
                        i = bracket_end + 2 + close_paren + 1;
                        continue;
                    }
                }
            }
        }
        // Bold/italic `**` or `__`
        if i + 1 < chars.len()
            && ((chars[i] == '*' && chars[i + 1] == '*')
                || (chars[i] == '_' && chars[i + 1] == '_'))
        {
            i += 2;
            continue;
        }
        if chars[i] == '`' {
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    // Strip trailing GitHub PR author attribution: ` by @user in https://...`
    let cleaned = if let Some(idx) = out.rfind(" by @") {
        let tail = &out[idx..];
        if tail.contains(" in http") || tail.contains(" in #") {
            out[..idx].trim()
        } else {
            out.trim()
        }
    } else {
        out.trim()
    };
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedSectionKind {
    Notices,
    Added,
    Changed,
    Fixed,
    Mixed,
}

fn classify_heading(heading_text: &str) -> ParsedSectionKind {
    let lower = heading_text.to_ascii_lowercase();
    if lower.contains("notice")
        || lower.contains("action required")
        || lower.contains("breaking")
        || lower.contains("migration")
        || lower.contains("important")
        || heading_text.contains("更新后请完成")
        || heading_text.contains("升级须知")
        || heading_text.contains("重要提示")
        || heading_text.contains("注意事项")
    {
        return ParsedSectionKind::Notices;
    }
    let has_added = lower.starts_with("added")
        || lower.starts_with("new")
        || lower.contains("new features")
        || lower == "features"
        || heading_text.contains("新增")
        || heading_text.contains("新功能");
    let has_fixed = lower.starts_with("fixed")
        || lower.contains("bug fix")
        || lower == "fixes"
        || (heading_text.contains("修复") && !heading_text.contains("优化") && !heading_text.contains("改进"));
    let has_changed = lower.starts_with("changed")
        || lower.starts_with("improved")
        || lower.contains("improvement")
        || lower.contains("enhancements")
        || (heading_text.contains("改进") && !heading_text.contains("修复"))
        || (heading_text.contains("优化") && !heading_text.contains("修复"));

    match (has_added, has_changed, has_fixed) {
        (true, false, false) => ParsedSectionKind::Added,
        (false, true, false) => ParsedSectionKind::Changed,
        (false, false, true) => ParsedSectionKind::Fixed,
        _ => ParsedSectionKind::Mixed,
    }
}

fn classify_mixed_item(item: &str) -> WhatsNewGroupType {
    let headline = item.lines().next().unwrap_or(item).trim();
    let lower = headline.to_ascii_lowercase();
    if lower.starts_with("fix")
        || lower.starts_with("bugfix")
        || lower.starts_with("resolve")
        || lower.starts_with("prevent")
        || lower.starts_with("stop ")
        || lower.starts_with("remove fake")
        || lower.starts_with("guard")
        || headline.contains("修复")
        || headline.contains("消除")
        || headline.contains("解决")
        || headline.contains("防崩溃")
        || headline.contains("彻底移除伪造")
        || headline.contains("停止跨设备")
    {
        return WhatsNewGroupType::Fixed;
    }
    if lower.starts_with("feat")
        || lower.starts_with("add")
        || lower.starts_with("new ")
        || lower.starts_with("native ")
        || lower.starts_with("support ")
        || lower.starts_with("introduce")
        || lower.starts_with("full openbot catalog")
        || lower.starts_with("one-click")
        || lower.contains("added ")
        || headline.contains("新增")
        || headline.contains("支持")
        || headline.contains("上架")
        || headline.contains("全链路")
        || headline.contains("内置")
        || headline.contains("原生")
    {
        return WhatsNewGroupType::Added;
    }
    WhatsNewGroupType::Changed
}

fn parse_bullet_line(line: &str) -> Option<(usize, &str)> {
    let indent = line.chars().take_while(|c| c.is_whitespace()).count();
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("• "))
    {
        return Some((indent, rest.trim()));
    }
    None
}

fn format_bullet_with_subitems(raw_lead: &str, sub_items: &[String]) -> String {
    // Check for explicit bold lead: `**Headline**：detail` or `**Headline**: detail` or `**Headline**`
    let trimmed = raw_lead.trim();
    let (mut headline, mut inline_detail) = if let Some(after_open) = trimmed.strip_prefix("**") {
        if let Some(close_idx) = after_open.find("**") {
            let bold_part = strip_inline_markdown(&after_open[..close_idx]);
            let rest = after_open[close_idx + 2..].trim();
            let rest_clean = rest
                .strip_prefix('：')
                .or_else(|| rest.strip_prefix(':'))
                .or_else(|| rest.strip_prefix("—"))
                .or_else(|| rest.strip_prefix("–"))
                .or_else(|| rest.strip_prefix("- "))
                .unwrap_or(rest)
                .trim();
            let bold_clean = bold_part
                .trim_end_matches('：')
                .trim_end_matches(':')
                .trim()
                .to_string();
            (bold_clean, strip_inline_markdown(rest_clean))
        } else {
            (strip_inline_markdown(trimmed), String::new())
        }
    } else {
        (strip_inline_markdown(trimmed), String::new())
    };

    // Strip conventional commit prefix (`feat(scope): `, `fix: `) while keeping clean prose.
    for prefix in [
        "feat:", "fix:", "chore:", "refactor:", "perf:", "docs:", "style:", "test:",
    ] {
        if headline
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        {
            headline = headline[prefix.len()..].trim().to_string();
            break;
        }
    }
    if let Some(colon_pos) = headline.find("):") {
        let prefix = &headline[..colon_pos];
        if let Some(open_paren) = prefix.find('(') {
            let kind = prefix[..open_paren].trim().to_ascii_lowercase();
            if matches!(
                kind.as_str(),
                "feat" | "fix" | "chore" | "refactor" | "perf" | "docs" | "release"
            ) {
                headline = headline[colon_pos + 2..].trim().to_string();
            }
        }
    }

    if !sub_items.is_empty() {
        let joined_subs = sub_items
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        if !inline_detail.is_empty() {
            inline_detail.push(' ');
        }
        inline_detail.push_str(&joined_subs);
    }

    if !headline.is_empty() && !inline_detail.is_empty() {
        format!("{headline}\n{inline_detail}")
    } else if !headline.is_empty() {
        headline
    } else {
        inline_detail
    }
}

/// Parses a GitHub Release Markdown body into a structured [`WhatsNewRelease`].
pub fn parse_github_release_markdown(
    version: &str,
    date_raw: &str,
    body: &str,
    is_chinese: bool,
    url: Option<String>,
) -> Option<WhatsNewRelease> {
    let clean_ver = sanitize_release_version(version)?;
    if is_stub_release_notes(body) {
        return None;
    }
    let section_body = select_bilingual_markdown_section(body, is_chinese);
    let mut section = ParsedSectionKind::Mixed;
    let mut notices: Vec<String> = Vec::new();
    let mut added: Vec<String> = Vec::new();
    let mut changed: Vec<String> = Vec::new();
    let mut fixed: Vec<String> = Vec::new();

    let mut current_top: Option<(ParsedSectionKind, String, Vec<String>)> = None;
    let mut in_alert_quote = false;
    let mut alert_lines: Vec<String> = Vec::new();

    let flush_top = |slot: &mut Option<(ParsedSectionKind, String, Vec<String>)>,
                     notices: &mut Vec<String>,
                     added: &mut Vec<String>,
                     changed: &mut Vec<String>,
                     fixed: &mut Vec<String>| {
        if let Some((sec, lead, subs)) = slot.take() {
            let formatted = format_bullet_with_subitems(&lead, &subs);
            if formatted.trim().is_empty() {
                return;
            }
            match sec {
                ParsedSectionKind::Notices => notices.push(formatted),
                ParsedSectionKind::Added => added.push(formatted),
                ParsedSectionKind::Changed => changed.push(formatted),
                ParsedSectionKind::Fixed => fixed.push(formatted),
                ParsedSectionKind::Mixed => match classify_mixed_item(&formatted) {
                    WhatsNewGroupType::Added => added.push(formatted),
                    WhatsNewGroupType::Changed => changed.push(formatted),
                    WhatsNewGroupType::Fixed => fixed.push(formatted),
                },
            }
        }
    };

    let flush_alert = |in_alert: &mut bool, lines: &mut Vec<String>, notices: &mut Vec<String>| {
        if *in_alert {
            *in_alert = false;
            let joined = strip_inline_markdown(&lines.join(" "));
            lines.clear();
            if !joined.is_empty() && !is_boilerplate_line(&joined) {
                notices.push(joined);
            }
        }
    };

    for raw_line in section_body.lines() {
        let trimmed = raw_line.trim();
        if is_boilerplate_line(trimmed) {
            flush_alert(&mut in_alert_quote, &mut alert_lines, &mut notices);
            continue;
        }

        // GitHub alert blockquotes (`> [!IMPORTANT]`, `> [!WARNING]`, `> [!CAUTION]`)
        if let Some(quoted) = trimmed.strip_prefix('>') {
            let q = quoted.trim();
            if q.eq_ignore_ascii_case("[!IMPORTANT]")
                || q.eq_ignore_ascii_case("[!WARNING]")
                || q.eq_ignore_ascii_case("[!CAUTION]")
            {
                flush_top(
                    &mut current_top,
                    &mut notices,
                    &mut added,
                    &mut changed,
                    &mut fixed,
                );
                flush_alert(&mut in_alert_quote, &mut alert_lines, &mut notices);
                in_alert_quote = true;
                continue;
            }
            if in_alert_quote && !q.is_empty() {
                alert_lines.push(q.to_string());
            }
            continue;
        } else {
            flush_alert(&mut in_alert_quote, &mut alert_lines, &mut notices);
        }

        // Markdown headings (`## ...`, `### ...`)
        if trimmed.starts_with('#') {
            flush_top(
                &mut current_top,
                &mut notices,
                &mut added,
                &mut changed,
                &mut fixed,
            );
            let heading = strip_inline_markdown(trimmed.trim_start_matches('#').trim());
            let level = trimmed.chars().take_while(|&c| c == '#').count();
            if level >= 2 && !heading.is_empty() {
                let classified = classify_heading(&heading);
                // Ignore top-level release title like `## Fabushi v2.0.13`
                if level == 2 && heading.to_ascii_lowercase().starts_with("fabushi ") {
                    continue;
                }
                section = classified;
            }
            continue;
        }

        if let Some((indent, content)) = parse_bullet_line(raw_line) {
            if is_boilerplate_line(content) {
                continue;
            }
            if indent >= 2 {
                if let Some((_, _, ref mut subs)) = current_top {
                    let sub_clean = strip_inline_markdown(content);
                    if !sub_clean.is_empty() {
                        subs.push(sub_clean);
                    }
                    continue;
                }
            }
            flush_top(
                &mut current_top,
                &mut notices,
                &mut added,
                &mut changed,
                &mut fixed,
            );
            current_top = Some((section, content.to_string(), Vec::new()));
        } else if current_top.is_none() && section == ParsedSectionKind::Notices {
            let clean = strip_inline_markdown(trimmed);
            if !clean.is_empty() {
                notices.push(clean);
            }
        }
    }

    flush_alert(&mut in_alert_quote, &mut alert_lines, &mut notices);
    flush_top(
        &mut current_top,
        &mut notices,
        &mut added,
        &mut changed,
        &mut fixed,
    );

    let mut groups = Vec::new();
    if !added.is_empty() {
        groups.push(WhatsNewGroup {
            kind: WhatsNewGroupType::Added,
            items: added,
        });
    }
    if !changed.is_empty() {
        groups.push(WhatsNewGroup {
            kind: WhatsNewGroupType::Changed,
            items: changed,
        });
    }
    if !fixed.is_empty() {
        groups.push(WhatsNewGroup {
            kind: WhatsNewGroupType::Fixed,
            items: fixed,
        });
    }

    let rel = WhatsNewRelease {
        version: clean_ver,
        date: extract_iso_date(date_raw).unwrap_or_default(),
        notices,
        groups,
        url,
    };
    if rel.is_empty() {
        None
    } else {
        Some(rel)
    }
}

fn parse_github_release_dto(dto: GitHubReleaseItemDto, is_chinese: bool) -> Option<WhatsNewRelease> {
    if dto.draft {
        return None;
    }
    let raw_ver = if !dto.tag_name.trim().is_empty() {
        dto.tag_name.as_str()
    } else {
        dto.name.as_deref().unwrap_or("")
    };
    let date_src = dto
        .published_at
        .as_deref()
        .or(dto.created_at.as_deref())
        .unwrap_or("");
    let body = dto.body.as_deref().unwrap_or("");
    parse_github_release_markdown(raw_ver, date_src, body, is_chinese, dto.html_url)
}

/// Parses either OpenBot structured JSON, bilingual bundled JSON, or GitHub Releases API JSON.
pub fn parse_whats_new_payload(body: &str, is_chinese: bool) -> Result<Vec<WhatsNewRelease>, String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err("Empty release notes payload".to_string());
    }

    // 1. Bilingual bundled JSON (`[{ version, date, zh: {...}, en: {...} }]`)
    if let Ok(raw_vals) = serde_json::from_str::<Vec<serde_json::Value>>(trimmed) {
        let looks_bilingual = raw_vals
            .iter()
            .any(|v| v.get("zh").is_some() || v.get("en").is_some());
        if looks_bilingual {
            return parse_bundled_localized_json(trimmed, is_chinese);
        }

        // 2. OpenBot structured JSON (`[{ version, date, notices, groups }]`)
        let looks_structured = raw_vals
            .iter()
            .any(|v| v.get("groups").is_some() && v.get("version").is_some());
        if looks_structured {
            let parsed: Vec<WhatsNewRelease> = serde_json::from_str(trimmed)
                .map_err(|e| format!("Invalid structured whats-new JSON: {e}"))?;
            return Ok(parsed
                .into_iter()
                .filter_map(|mut r| {
                    r.version = sanitize_release_version(&r.version)?;
                    r.date = extract_iso_date(&r.date).unwrap_or_default();
                    Some(r)
                })
                .collect());
        }

        // 3. GitHub Releases API array (`[{ tag_name, body, published_at, ... }]`)
        if let Ok(dtos) = serde_json::from_str::<Vec<GitHubReleaseItemDto>>(trimmed) {
            return Ok(dtos
                .into_iter()
                .filter_map(|dto| parse_github_release_dto(dto, is_chinese))
                .collect());
        }
    }

    // 4. Single GitHub Release JSON object
    if let Ok(dto) = serde_json::from_str::<GitHubReleaseItemDto>(trimmed) {
        return Ok(parse_github_release_dto(dto, is_chinese)
            .into_iter()
            .collect());
    }

    Err("Unrecognized release notes JSON format".to_string())
}

fn handoff_to_release(handoff: &PendingUpdateHandoff, is_chinese: bool) -> Option<WhatsNewRelease> {
    let body = handoff.release_notes.as_deref()?;
    let date = handoff.published_at.as_deref().unwrap_or("");
    parse_github_release_markdown(&handoff.target_version, date, body, is_chinese, None)
}

fn merge_remote_and_bundled(
    remote: Vec<WhatsNewRelease>,
    bundled: Vec<WhatsNewRelease>,
) -> Vec<WhatsNewRelease> {
    let mut by_version: HashMap<String, WhatsNewRelease> = HashMap::new();
    for rel in remote {
        if let Some(v) = sanitize_release_version(&rel.version) {
            by_version.insert(v, rel);
        }
    }
    // Prefer handcrafted localized bundled entries when available, keeping remote date/url if present.
    for mut local in bundled {
        let Some(v) = sanitize_release_version(&local.version) else {
            continue;
        };
        if let Some(existing) = by_version.get(&v) {
            if local.date.is_empty() && !existing.date.is_empty() {
                local.date = existing.date.clone();
            }
            if local.url.is_none() && existing.url.is_some() {
                local.url = existing.url.clone();
            }
        }
        by_version.insert(v, local);
    }
    let mut merged: Vec<WhatsNewRelease> = by_version.into_values().collect();
    merged.sort_by(|a, b| compare_semver(&b.version, &a.version));
    merged
}

/// Fetches and resolves release notes for `(previous_version, current_version]` with automatic
/// GitHub Releases discovery + bundled bilingual fallback + one-click handoff offline fallback.
pub async fn load_whats_new_releases_with_options(
    feed_override: Option<&str>,
    current_version: &str,
    previous_version: Option<&str>,
    is_chinese: bool,
    handoff_fallback: Option<&PendingUpdateHandoff>,
    opts: &UpdaterNetworkOptions,
) -> Result<Vec<WhatsNewRelease>, String> {
    let env_override = std::env::var("FABUSHI_WHATS_NEW_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let custom_url = feed_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(env_override);

    if let Some(url) = custom_url {
        let raw = if let Some(local_path) = file_url_to_path(&url) {
            fs::read_to_string(&local_path).map_err(|e| {
                format!(
                    "Failed reading local whats-new feed {}: {e}",
                    local_path.display()
                )
            })?
        } else {
            let resp = send_metadata_get(
                &url,
                Some("application/vnd.github+json, application/json"),
                opts,
                Duration::from_secs(10),
            )
            .await
            .map_err(|e| format!("Failed fetching whats-new feed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("Whats-new feed returned HTTP {}", resp.status()));
            }
            resp.text()
                .await
                .map_err(|e| format!("Failed reading whats-new feed body: {e}"))?
        };
        let parsed = parse_whats_new_payload(&raw, is_chinese)?;
        return Ok(select_whats_new_releases(
            &parsed,
            current_version,
            previous_version,
        ));
    }

    let bundled = bundled_whats_new_releases(is_chinese);
    let remote_res = async {
        let resp = send_metadata_get(
            DEFAULT_GITHUB_RELEASES_API_URL,
            Some("application/vnd.github+json"),
            opts,
            Duration::from_secs(10),
        )
        .await
        .map_err(|e| format!("GitHub releases request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "GitHub releases API returned HTTP {}",
                resp.status()
            ));
        }
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Failed reading GitHub releases response: {e}"))?;
        parse_whats_new_payload(&body, is_chinese)
    }
    .await;

    match remote_res {
        Ok(remote) => {
            let mut merged = merge_remote_and_bundled(remote, bundled);
            if let Some(handoff_rel) = handoff_fallback.and_then(|h| handoff_to_release(h, is_chinese))
            {
                if !merged
                    .iter()
                    .any(|r| compare_semver(&r.version, &handoff_rel.version) == Ordering::Equal)
                {
                    merged.push(handoff_rel);
                }
            }
            Ok(select_whats_new_releases(
                &merged,
                current_version,
                previous_version,
            ))
        }
        Err(remote_err) => {
            let mut offline = bundled;
            if let Some(handoff_rel) = handoff_fallback.and_then(|h| handoff_to_release(h, is_chinese))
            {
                if !offline
                    .iter()
                    .any(|r| compare_semver(&r.version, &handoff_rel.version) == Ordering::Equal)
                {
                    offline.push(handoff_rel);
                }
            }
            let selected = select_whats_new_releases(&offline, current_version, previous_version);
            if !selected.is_empty() && !summarize_whats_new(&selected).is_empty() {
                Ok(selected)
            } else {
                Err(remote_err)
            }
        }
    }
}
