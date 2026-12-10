//! Compact single-line round-end TaskSpace status summary and unhandled-page notice folding.
//!
//! At the end of every `BrowserCodeRunner` or `BrowserRunEngine` round, formats a concise
//! single-line status report showing every TaskSpace the round operated, its ownership/lifecycle
//! state (`ready`, `user_control`, `finished`, `closed`, `unknown`), open pages with provenance
//! (`(user)`) and newly discovered popup tags (`(new from p1)`), RAM reuse reminders when >=5
//! agent-created pages remain open, and kept-page cleanup reminders after `finish({ keep })`.
//!
//! Example output:
//! ```text
//! [7 "trip" ready: p1 "Flights", p3 "Seat map" (new from p1), p4 "Login" (user)]
//! ```

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::page_ledger::PageOrigin;

/// Number of open agent-created pages in a single `ready` TaskSpace at which a RAM reuse/close
/// hint is appended to the round-end status line.
pub const REUSE_HINT_PAGE_COUNT: usize = 5;

/// Lifecycle and ownership state of a TaskSpace reported in the round-end status line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundSpaceState {
    Ready,
    UserControl,
    Finished,
    Closed,
    #[default]
    Unknown,
}

impl RoundSpaceState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::UserControl => "user_control",
            Self::Finished => "finished",
            Self::Closed => "closed",
            Self::Unknown => "unknown",
        }
    }
}

/// Summary of one open page listed inside a `ready` or `finished` TaskSpace status line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundStatusPage {
    pub label: String,
    pub title: String,
    pub target_id: String,
    #[serde(default)]
    pub opened_by: PageOrigin,
    /// `true` when opened by the agent for the current task (counted toward the RAM reuse hint).
    #[serde(default)]
    pub created_in_task: bool,
}

/// Snapshot of one TaskSpace's round-end state and optional open page list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundSpaceStatus {
    pub state: RoundSpaceState,
    /// `None` means the page list was intentionally not read (e.g., `user_control`, `closed`, `unknown`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<Vec<RoundStatusPage>>,
    /// `true` when the human user originally created the space (kept pages stay with the user, so
    /// no cleanup reminder is appended after `finish`).
    #[serde(default)]
    pub created_by_user: bool,
}

/// Newly opened page (such as a `target="_blank"` or `window.open` popup) discovered during a
/// round that the script has not yet directly observed or operated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnhandledPageNotice {
    pub space_id: u64,
    pub target_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opener_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Result of formatting a round-end status line and folding matching unhandled page notices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedRoundStatus {
    /// Compact single-line status (empty string when no spaces were touched).
    pub line: String,
    /// Unhandled page notices for targets not already folded into `line`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining_notices: Vec<UnhandledPageNotice>,
}

/// Tracks TaskSpaces touched during one browser round, their cached statuses, and any newly
/// discovered unhandled pages so a compact single-line summary can be emitted on round completion.
#[derive(Debug, Clone, Default)]
pub struct RoundStatusTracker {
    touched_order: Vec<u64>,
    touched_names: HashMap<u64, String>,
    statuses: HashMap<u64, RoundSpaceStatus>,
    refresh_failures: HashMap<u64, String>,
    pending_notices: Vec<UnhandledPageNotice>,
    observed_pages: HashSet<(u64, String)>,
}

impl RoundStatusTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Convenience constructor for single-page runs (such as single-session `BrowserRunEngine`).
    pub fn from_single_page(
        space_id: u64,
        space_name: impl Into<String>,
        label: impl Into<String>,
        title: impl Into<String>,
        target_id: impl Into<String>,
    ) -> Self {
        let mut tracker = Self::new();
        tracker.touch_space(space_id, space_name);
        tracker.record_space_status(
            space_id,
            RoundSpaceStatus {
                state: RoundSpaceState::Ready,
                pages: Some(vec![RoundStatusPage {
                    label: label.into(),
                    title: title.into(),
                    target_id: target_id.into(),
                    opened_by: PageOrigin::Agent,
                    created_in_task: true,
                }]),
                created_by_user: false,
            },
        );
        tracker
    }

    pub fn is_empty(&self) -> bool {
        self.touched_order.is_empty()
    }

    pub fn touched_space_ids(&self) -> Vec<u64> {
        self.touched_order.clone()
    }

    /// Records that this round operated `space_id`. Preserves first-touch ordering while updating
    /// the space display name to the latest known value.
    pub fn touch_space(&mut self, space_id: u64, name: impl Into<String>) {
        if !self.touched_names.contains_key(&space_id) {
            self.touched_order.push(space_id);
        }
        self.touched_names.insert(space_id, name.into());
    }

    /// Caches the latest known status for `space_id`. Ignored if a final refresh failure has
    /// already frozen `space_id` as `unknown`.
    pub fn record_space_status(&mut self, space_id: u64, mut status: RoundSpaceStatus) {
        if self.refresh_failures.contains_key(&space_id) {
            return;
        }
        if let Some(ref mut pages) = status.pages {
            sort_round_status_pages(pages);
        }
        self.statuses.insert(space_id, status);
    }

    /// Clears cached status and failure state across an ownership boundary (`claim` / `take_over`).
    pub fn forget_space_status(&mut self, space_id: u64) {
        self.statuses.remove(&space_id);
        self.refresh_failures.remove(&space_id);
    }

    /// Freezes `space_id` as `unknown` with an explicit diagnostic reason when round-end refresh
    /// fails or hits its deadline.
    pub fn record_refresh_failure(&mut self, space_id: u64, reason: impl Into<String>) {
        self.refresh_failures.insert(space_id, reason.into());
        self.statuses.insert(
            space_id,
            RoundSpaceStatus {
                state: RoundSpaceState::Unknown,
                pages: None,
                created_by_user: false,
            },
        );
    }

    /// Updates a cached `ready` space's page list when a page is opened or updated during the round.
    pub fn add_page(&mut self, space_id: u64, page: RoundStatusPage) {
        let Some(status) = self.statuses.get_mut(&space_id) else {
            return;
        };
        if status.state != RoundSpaceState::Ready {
            return;
        }
        let Some(ref mut pages) = status.pages else {
            return;
        };
        pages.retain(|item| item.label != page.label);
        pages.push(page);
        sort_round_status_pages(pages);
    }

    /// Removes a closed page from a cached `ready` space's page list.
    pub fn remove_page(&mut self, space_id: u64, label: &str) {
        let Some(status) = self.statuses.get_mut(&space_id) else {
            return;
        };
        if status.state != RoundSpaceState::Ready {
            return;
        }
        if let Some(ref mut pages) = status.pages {
            pages.retain(|item| item.label != label);
        }
    }

    /// Records a newly discovered unhandled page (popup/new tab) unless already observed.
    pub fn record_unhandled_page(&mut self, notice: UnhandledPageNotice) {
        let key = (notice.space_id, notice.target_id.clone());
        if self.observed_pages.contains(&key) {
            return;
        }
        if let Some(existing) = self
            .pending_notices
            .iter_mut()
            .find(|n| n.space_id == notice.space_id && n.target_id == notice.target_id)
        {
            if !notice.label.is_empty() {
                existing.label = notice.label;
            }
            if notice.opener_label.is_some() {
                existing.opener_label = notice.opener_label;
            }
            if notice.url.is_some() {
                existing.url = notice.url;
            }
            return;
        }
        self.pending_notices.push(notice);
    }

    /// Marks a page as directly observed/operated by the script so it no longer triggers an
    /// unhandled-page tag or notice.
    pub fn mark_page_observed(&mut self, space_id: u64, target_id: &str) {
        self.observed_pages.insert((space_id, target_id.to_string()));
        self.pending_notices
            .retain(|n| !(n.space_id == space_id && n.target_id == target_id));
    }

    /// Drops notice tracking for a page that was closed.
    pub fn forget_page_notice(&mut self, space_id: u64, target_id: &str) {
        self.observed_pages
            .remove(&(space_id, target_id.to_string()));
        self.pending_notices
            .retain(|n| !(n.space_id == space_id && n.target_id == target_id));
    }

    /// Clears all pending/observed page notices for a space reaching a terminal state.
    pub fn clear_space_notices(&mut self, space_id: u64) {
        self.pending_notices.retain(|n| n.space_id != space_id);
        self.observed_pages.retain(|(sid, _)| *sid != space_id);
    }

    pub fn peek_unhandled_notices(&self) -> Vec<UnhandledPageNotice> {
        self.pending_notices.clone()
    }

    pub fn consume_unhandled_notices(&mut self) -> Vec<UnhandledPageNotice> {
        std::mem::take(&mut self.pending_notices)
    }

    /// Formats the compact single-line round status using the provided `notices` slice.
    pub fn format(&self, notices: &[UnhandledPageNotice]) -> FormattedRoundStatus {
        format_round_status(self, notices)
    }

    /// Consumes internally recorded unhandled page notices and formats the round status line.
    pub fn format_consuming_notices(&mut self) -> FormattedRoundStatus {
        let notices = self.consume_unhandled_notices();
        format_round_status(self, &notices)
    }

    /// Convenience helper returning `Some(line)` when at least one space was touched.
    pub fn format_line(&self, notices: &[UnhandledPageNotice]) -> Option<String> {
        let formatted = self.format(notices);
        (!formatted.line.is_empty()).then_some(formatted.line)
    }
}

/// Sorts pages in permanent ledger-label numerical order (`p2` before `p10`).
pub fn sort_round_status_pages(pages: &mut [RoundStatusPage]) {
    pages.sort_by(|a, b| {
        label_number(&a.label)
            .cmp(&label_number(&b.label))
            .then_with(|| a.label.cmp(&b.label))
    });
}

/// Formats a compact single-line round-end summary for all spaces touched in `tracker`, folding
/// matching unhandled page notices inline (`(new from p1)`) and returning any remaining notices.
pub fn format_round_status(
    tracker: &RoundStatusTracker,
    notices: &[UnhandledPageNotice],
) -> FormattedRoundStatus {
    if tracker.touched_order.is_empty() {
        return FormattedRoundStatus {
            line: String::new(),
            remaining_notices: notices.to_vec(),
        };
    }

    let mut notice_by_target: HashMap<(u64, &str), usize> = HashMap::with_capacity(notices.len());
    for (idx, notice) in notices.iter().enumerate() {
        notice_by_target.insert((notice.space_id, notice.target_id.as_str()), idx);
    }

    let mut folded_indices: HashSet<usize> = HashSet::new();
    let mut parts: Vec<String> = Vec::with_capacity(tracker.touched_order.len());

    for &space_id in &tracker.touched_order {
        let name = tracker
            .touched_names
            .get(&space_id)
            .map(String::as_str)
            .unwrap_or("");
        let unknown_fallback = RoundSpaceStatus {
            state: RoundSpaceState::Unknown,
            pages: None,
            created_by_user: false,
        };
        let status = tracker.statuses.get(&space_id).unwrap_or(&unknown_fallback);
        let head = format!(
            "{space_id} {} {}",
            json_quote_single_line(name),
            status.state.as_str()
        );

        if status.state == RoundSpaceState::Unknown {
            let reason = tracker
                .refresh_failures
                .get(&space_id)
                .map(String::as_str)
                .unwrap_or("status not verified before exit");
            parts.push(format!("{head} ({reason}, check listTaskSpaces())"));
            continue;
        }

        let mut page_parts: Vec<String> = Vec::new();
        if let Some(ref pages) = status.pages {
            for page in pages {
                let matched_notice = notice_by_target
                    .get(&(space_id, page.target_id.as_str()))
                    .copied()
                    .map(|idx| {
                        folded_indices.insert(idx);
                        &notices[idx]
                    });
                let tags = page_tags(page, matched_notice);
                let suffix = if tags.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", tags.join(", "))
                };
                page_parts.push(format!(
                    "{} {}{}",
                    page.label,
                    json_quote_single_line(&page.title),
                    suffix
                ));
            }
        }

        let base = if page_parts.is_empty() {
            head
        } else {
            format!("{head}: {}", page_parts.join(", "))
        };
        parts.push(format!("{base}{}{}", reuse_hint(status), kept_hint(status)));
    }

    let remaining_notices = notices
        .iter()
        .enumerate()
        .filter_map(|(idx, notice)| (!folded_indices.contains(&idx)).then(|| notice.clone()))
        .collect();

    FormattedRoundStatus {
        line: format!("[{}]", parts.join("; ")),
        remaining_notices,
    }
}

/// Formats any unhandled page notices that were not folded into the round status line.
pub fn format_unhandled_page_notices(notices: &[UnhandledPageNotice]) -> String {
    if notices.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = notices
        .iter()
        .map(|notice| {
            let source = notice
                .opener_label
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|op| format!(" from {op}"))
                .unwrap_or_default();
            let url = one_line(
                notice
                    .url
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("about:blank"),
            );
            format!("Unhandled page {}{}: {}", notice.label, source, url)
        })
        .collect();
    format!("[fabushi-browser:pages]\n{}\n", lines.join("\n"))
}

fn reuse_hint(status: &RoundSpaceStatus) -> String {
    if status.state != RoundSpaceState::Ready {
        return String::new();
    }
    let own: Vec<&str> = status
        .pages
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|page| page.created_in_task)
        .map(|page| page.label.as_str())
        .collect();
    if own.len() < REUSE_HINT_PAGE_COUNT {
        return String::new();
    }
    format!(
        " | you opened {} Pages ({}); to save RAM, consider reusing ones you have already used with goto() or closing them with page.close()",
        own.len(),
        own.join(", ")
    )
}

fn kept_hint(status: &RoundSpaceStatus) -> String {
    if status.state != RoundSpaceState::Finished || status.created_by_user {
        return String::new();
    }
    let kept: Vec<&str> = status
        .pages
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|page| page.opened_by == PageOrigin::Agent)
        .map(|page| page.label.as_str())
        .collect();
    if kept.is_empty() {
        return String::new();
    }
    let pronoun = if kept.len() == 1 { "it" } else { "them" };
    format!(
        " | kept {} for the user; when the user is done with {pronoun}, claim the space and call finish({{ keep: [] }})",
        kept.join(", ")
    )
}

fn page_tags(page: &RoundStatusPage, notice: Option<&UnhandledPageNotice>) -> Vec<String> {
    let mut tags = Vec::new();
    if page.opened_by != PageOrigin::Agent {
        tags.push("user".to_string());
    }
    if let Some(n) = notice {
        match n.opener_label.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(opener) => tags.push(format!("new from {opener}")),
            None => tags.push("new".to_string()),
        }
    }
    tags
}

fn label_number(label: &str) -> u64 {
    label
        .strip_prefix('p')
        .and_then(|digits| {
            (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
                .then(|| digits.parse::<u64>().ok())
                .flatten()
        })
        .unwrap_or(u64::MAX)
}

fn json_quote_single_line(raw: &str) -> String {
    let collapsed = one_line(raw);
    serde_json::to_string(&collapsed).unwrap_or_else(|_| format!("\"{collapsed}\""))
}

fn one_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}
