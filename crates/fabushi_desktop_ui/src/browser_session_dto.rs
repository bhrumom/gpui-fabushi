//! Pure shared browser session persistence DTOs and URL validators lifted from
//! `views/app_shell/tab_session_store.rs` so `fabushi_desktop_browser` has zero cycle with `app_shell`.

use std::collections::HashSet;
use std::hash::Hash;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const MAX_PERSISTED_BROWSER_TABS: usize = 32;
pub const MAX_PERSISTED_CLOSED_BROWSER_TABS: usize = 20;
const MAX_URL_BYTES: usize = 4096;
const MAX_TITLE_BYTES: usize = 512;

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn truncate_utf8_str(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

pub fn clean_trimmed(raw: &str, max_bytes: usize) -> String {
    truncate_utf8_str(raw.trim(), max_bytes).to_string()
}

pub fn clean_opt(raw: Option<&str>, max_bytes: usize) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_utf8_str(s, max_bytes).to_string())
}

pub fn default_profile_id() -> String {
    "default".to_string()
}

fn bad_url_chars(u: &str) -> bool {
    u.bytes().any(|b| b < 0x20 || b == 0x7f) || u.chars().any(char::is_whitespace)
}

pub fn dedup_by_key_capped<T, K: Eq + Hash>(
    items: impl IntoIterator<Item = T>,
    cap: usize,
    mut key: impl FnMut(&T) -> K,
) -> Vec<T> {
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for item in items {
        if out.len() >= cap {
            break;
        }
        if seen.insert(key(&item)) {
            out.push(item);
        }
    }
    out
}

pub fn is_recordable_browser_url_basic(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

pub fn is_fabushi_app_uri_basic(uri: &str) -> bool {
    let bytes = uri.trim().as_bytes();
    let scheme = b"fabushi-app";
    bytes.len() > scheme.len() + 3
        && bytes
            .get(..scheme.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(scheme))
        && bytes.get(scheme.len()..scheme.len() + 3) == Some(b"://")
}

pub fn is_safe_http_url(url: &str) -> bool {
    let t = url.trim();
    !t.is_empty()
        && t.len() <= MAX_URL_BYTES
        && !bad_url_chars(t)
        && is_recordable_browser_url_basic(t)
        && t.split_once("://")
            .is_some_and(|(_, r)| !r.is_empty() && !r.starts_with('/'))
}

pub fn is_safe_persisted_browser_url(url: &str) -> bool {
    let t = url.trim();
    if t.is_empty() || t.len() > MAX_URL_BYTES || bad_url_chars(t) {
        return false;
    }
    is_safe_http_url(t)
        || t.eq_ignore_ascii_case("about:blank")
        || (is_fabushi_app_uri_basic(t)
            && t.split_once("://")
                .is_some_and(|(_, r)| !r.is_empty() && !r.starts_with('/')))
}

pub fn normalize_browser_inspector_tab(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "copilot" => Some("copilot"),
        "recorder" => Some("recorder"),
        "session" => Some("session"),
        "store" => Some("store"),
        "design" => Some("design"),
        _ => None,
    }
}

pub fn parse_numeric_tab_seq(tab_id: &str) -> Option<u64> {
    tab_id.rsplit('-').next()?.parse::<u64>().ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedBrowserTab {
    pub id: String,
    pub title: String,
    pub url: String,
    pub nav_history: Vec<String>,
    pub nav_index: usize,
    #[serde(default = "default_profile_id")]
    pub profile_id: String,
    pub profile_hue: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedClosedBrowserTab {
    pub title: String,
    pub url: String,
    pub index: usize,
    pub profile_id: Option<String>,
    pub profile_hue: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedBrowserSession {
    pub tabs: Vec<PersistedBrowserTab>,
    pub active_tab_id: Option<String>,
    pub next_tab_seq: u64,
    pub closed_tabs: Vec<PersistedClosedBrowserTab>,
    pub page_tabs_shown: bool,
    pub inspector_open: bool,
    pub inspector_tab: Option<String>,
    pub user_task_space_tab_ids: Vec<String>,
}

impl PersistedBrowserSession {
    pub fn sanitize(&mut self) {
        self.tabs = dedup_by_key_capped(
            std::mem::take(&mut self.tabs).into_iter().filter_map(|mut tab| {
                tab.id = clean_trimmed(&tab.id, 128);
                tab.url = tab.url.trim().to_string();
                if tab.id.is_empty() || !is_safe_persisted_browser_url(&tab.url) {
                    return None;
                }
                tab.title = clean_trimmed(&tab.title, MAX_TITLE_BYTES);
                tab.profile_id = clean_trimmed(&tab.profile_id, 64);
                if tab.profile_id.is_empty() {
                    tab.profile_id = default_profile_id();
                }
                let (mut history, mut next_idx) = (Vec::new(), 0usize);
                for (idx, raw) in tab.nav_history.into_iter().enumerate() {
                    let u = raw.trim();
                    if is_safe_persisted_browser_url(u) {
                        if idx <= tab.nav_index {
                            next_idx = history.len();
                        }
                        history.push(u.to_string());
                        if history.len() >= 64 {
                            break;
                        }
                    }
                }
                if history.is_empty() {
                    history.push(tab.url.clone());
                    next_idx = 0;
                } else {
                    next_idx = next_idx.min(history.len() - 1);
                }
                tab.nav_history = history;
                tab.nav_index = next_idx;
                Some(tab)
            }),
            MAX_PERSISTED_BROWSER_TABS,
            |t| t.id.clone(),
        );
        let max_seq = self
            .tabs
            .iter()
            .filter_map(|t| parse_numeric_tab_seq(&t.id))
            .max()
            .unwrap_or(0);
        let live: HashSet<&str> = self.tabs.iter().map(|t| t.id.as_str()).collect();
        self.active_tab_id = self
            .active_tab_id
            .as_deref()
            .map(str::trim)
            .filter(|id| live.contains(id))
            .map(ToString::to_string)
            .or_else(|| self.tabs.first().map(|t| t.id.clone()));
        self.next_tab_seq = self.next_tab_seq.max(max_seq.saturating_add(1)).max(1);
        self.closed_tabs = std::mem::take(&mut self.closed_tabs)
            .into_iter()
            .filter_map(|mut ct| {
                ct.url = ct.url.trim().to_string();
                is_safe_http_url(&ct.url).then(|| {
                    ct.title = clean_trimmed(&ct.title, MAX_TITLE_BYTES);
                    ct.profile_id = clean_opt(ct.profile_id.as_deref(), 64);
                    ct
                })
            })
            .take(MAX_PERSISTED_CLOSED_BROWSER_TABS)
            .collect();
        self.inspector_tab = self
            .inspector_tab
            .as_deref()
            .and_then(normalize_browser_inspector_tab)
            .map(ToString::to_string);
        self.user_task_space_tab_ids = dedup_by_key_capped(
            std::mem::take(&mut self.user_task_space_tab_ids)
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|id| live.contains(id.as_str())),
            MAX_PERSISTED_BROWSER_TABS,
            |s| s.clone(),
        );
    }
}
