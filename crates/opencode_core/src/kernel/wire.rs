//! Priority write lanes (`WriteLane`, `PriorityWriteRouter`), typed network error
//! taxonomy (`WireError`, `WireKind`), captive-portal detection, and durable
//! Tier-0 [`OutboxEntry`] contracts (`OC-F05`).

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::state_machine::Attempt;

/// Write priority lane separating urgent control RPCs from session stream writes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WriteLane {
    /// Regular session operations (`/prompt`, `/shell`, `/command`, `/revert`).
    Session(String),
    /// High-priority non-blocking control RPCs (`/interrupt`, `/background`, `/permission`, `/form`).
    Control(String),
}

impl WriteLane {
    /// Returns `true` iff this lane is a priority control lane.
    #[inline]
    pub const fn is_control(&self) -> bool {
        matches!(self, Self::Control(_))
    }

    /// Returns `true` iff this lane is a standard session lane.
    #[inline]
    pub const fn is_session(&self) -> bool {
        matches!(self, Self::Session(_))
    }

    /// Returns the target session ID associated with this write lane.
    #[inline]
    pub fn session_id(&self) -> &str {
        match self {
            Self::Session(id) | Self::Control(id) => id.as_str(),
        }
    }
}

/// Write payload tagged with its [`WriteLane`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutedWrite<T> {
    pub lane: WriteLane,
    pub payload: T,
}

/// Strict two-tier FIFO write router guaranteeing [`WriteLane::Control`] writes
/// always dequeue ahead of [`WriteLane::Session`] writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorityWriteRouter<T> {
    control: VecDeque<RoutedWrite<T>>,
    session: VecDeque<RoutedWrite<T>>,
}

impl<T> Default for PriorityWriteRouter<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> PriorityWriteRouter<T> {
    /// Creates an empty [`PriorityWriteRouter`].
    pub const fn new() -> Self {
        Self {
            control: VecDeque::new(),
            session: VecDeque::new(),
        }
    }

    /// Enqueues a write payload onto its corresponding lane.
    pub fn enqueue(&mut self, lane: WriteLane, payload: T) {
        let is_control = lane.is_control();
        let entry = RoutedWrite { lane, payload };
        if is_control {
            self.control.push_back(entry);
        } else {
            self.session.push_back(entry);
        }
    }

    /// Dequeues the next write, ALWAYS prioritizing [`WriteLane::Control`] over
    /// [`WriteLane::Session`] (FIFO within each priority class).
    pub fn pop_next(&mut self) -> Option<RoutedWrite<T>> {
        self.control
            .pop_front()
            .or_else(|| self.session.pop_front())
    }

    /// Dequeues the next [`WriteLane::Control`] item without touching session writes.
    pub fn pop_control(&mut self) -> Option<RoutedWrite<T>> {
        self.control.pop_front()
    }

    /// Dequeues the next [`WriteLane::Session`] item without touching control writes.
    pub fn pop_session(&mut self) -> Option<RoutedWrite<T>> {
        self.session.pop_front()
    }

    /// Peeks at the next item that [`Self::pop_next`] would return.
    pub fn peek_next(&self) -> Option<&RoutedWrite<T>> {
        self.control.front().or_else(|| self.session.front())
    }

    /// Drops queued [`WriteLane::Session`] writes for `session_id`, leaving
    /// control writes and other sessions intact. Returns the number removed.
    pub fn clear_session(&mut self, session_id: &str) -> usize {
        let before = self.session.len();
        self.session
            .retain(|entry| entry.lane.session_id() != session_id);
        before - self.session.len()
    }

    /// Number of pending [`WriteLane::Control`] items.
    #[inline]
    pub fn control_len(&self) -> usize {
        self.control.len()
    }

    /// Number of pending [`WriteLane::Session`] items.
    #[inline]
    pub fn session_len(&self) -> usize {
        self.session.len()
    }

    /// Total number of pending items across both lanes.
    #[inline]
    pub fn len(&self) -> usize {
        self.control.len() + self.session.len()
    }

    /// Returns `true` when both lanes are empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.control.is_empty() && self.session.is_empty()
    }
}

/// Classification of transport and protocol wire failures.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WireKind {
    Unreachable,
    TimedOut,
    Dropped,
    HttpStatus(u16),
    SkillLoadError { skill: String },
    Redirected { location: Option<String> },
    NotOpenCode { content_type: Option<String> },
    TooLarge,
    PartialOutput,
    Cancelled,
}

/// Structured wire error separating definitive failures, transient retries,
/// and captive-portal/proxy interceptions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("{message}")]
pub struct WireError {
    pub kind: WireKind,
    pub message: String,
    pub retry_after_ms: Option<u64>,
}

impl WireError {
    /// Constructs a new [`WireError`].
    pub fn new(kind: WireKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after_ms: None,
        }
    }

    /// Attaches a server-hinted `Retry-After` delay in milliseconds.
    pub fn with_retry_after(mut self, retry_after_ms: u64) -> Self {
        self.retry_after_ms = Some(retry_after_ms);
        self
    }

    /// Returns `true` when the request definitely failed on the remote peer and
    /// will NOT later appear as a delivered receipt (`Unreachable`, definitive 4xx
    /// excluding `408`/`409`/`425`/`429`, or `SkillLoadError`).
    #[inline]
    pub const fn failed_for_sure(&self) -> bool {
        match self.kind {
            WireKind::Unreachable | WireKind::SkillLoadError { .. } => true,
            WireKind::HttpStatus(code) => {
                code >= 400 && code < 500 && !matches!(code, 408 | 409 | 425 | 429)
            }
            _ => false,
        }
    }

    /// Returns `true` when the failure is transient and safe to retry or reconcile
    /// (`TimedOut`, `Dropped`, `408`/`425`/`429`, `502`/`503`/`504`).
    #[inline]
    pub const fn transient(&self) -> bool {
        matches!(
            self.kind,
            WireKind::TimedOut
                | WireKind::Dropped
                | WireKind::HttpStatus(408 | 425 | 429 | 502 | 503 | 504)
        )
    }

    /// Returns `true` when a captive portal or reverse proxy intercepted the request
    /// (`Redirected` or `NotOpenCode`).
    #[inline]
    pub const fn intercepted(&self) -> bool {
        matches!(
            self.kind,
            WireKind::Redirected { .. } | WireKind::NotOpenCode { .. }
        )
    }
}

/// Classifies an HTTP response from an OpenCode JSON API endpoint, detecting:
/// - Captive-portal / proxy `3xx` redirects (`WireKind::Redirected`)
/// - HTML login pages returned with `200 OK` on JSON endpoints (`WireKind::NotOpenCode`)
/// - `502` `SkillLoadError` payloads (`WireKind::SkillLoadError { skill }`)
/// - Non-2xx HTTP status errors (`WireKind::HttpStatus(status)`)
pub fn classify_http_response(
    status: u16,
    content_type: Option<&str>,
    body_preview: &str,
    location: Option<&str>,
) -> Option<WireError> {
    if (300..400).contains(&status) {
        let loc = location.map(str::to_owned);
        let msg = match &loc {
            Some(target) => format!("HTTP {status} redirected unexpectedly to {target}"),
            None => format!("HTTP {status} redirected unexpectedly"),
        };
        return Some(WireError::new(WireKind::Redirected { location: loc }, msg));
    }

    if (200..300).contains(&status) {
        let ct_lower = content_type.map(str::to_ascii_lowercase);
        let ct_is_html = ct_lower
            .as_deref()
            .is_some_and(|ct| ct.contains("text/html") || ct.contains("application/xhtml"));
        let trimmed = body_preview.trim_start();
        let body_is_html = starts_with_ignore_ascii_case(trimmed, "<!doctype html")
            || starts_with_ignore_ascii_case(trimmed, "<html")
            || starts_with_ignore_ascii_case(trimmed, "<head")
            || starts_with_ignore_ascii_case(trimmed, "<body");

        if ct_is_html || body_is_html {
            return Some(WireError::new(
                WireKind::NotOpenCode {
                    content_type: content_type.map(str::to_owned),
                },
                "Endpoint returned HTML instead of an OpenCode JSON response (possible captive portal or proxy login page)",
            ));
        }
        return None;
    }

    if status == 502 {
        if let Some(skill) = extract_skill_load_error(body_preview) {
            return Some(WireError::new(
                WireKind::SkillLoadError {
                    skill: skill.clone(),
                },
                format!("Failed to load skill '{skill}' (HTTP 502)"),
            ));
        }
    }

    let detail = body_preview.trim();
    let msg = if detail.is_empty() {
        format!("HTTP error status {status}")
    } else {
        format!("HTTP {status}: {detail}")
    };
    Some(WireError::new(WireKind::HttpStatus(status), msg))
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn extract_skill_load_error(body: &str) -> Option<String> {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
        let is_skill_err = val
            .get("error")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("SkillLoadError"))
            || val
                .get("type")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("SkillLoadError"))
            || val
                .get("code")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("skill_load_error"));
        if is_skill_err {
            let skill = val
                .get("skill")
                .or_else(|| val.get("name"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            return Some(skill.to_string());
        }
    }
    if let Some(idx) = body.find("SkillLoadError") {
        let tail = body[idx + "SkillLoadError".len()..].trim_start_matches([':', ' ', '-', '\t']);
        let token: String = tail
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
            .collect();
        return Some(if token.is_empty() {
            "unknown".to_string()
        } else {
            token
        });
    }
    None
}

/// Durability status of a Tier-0 outbox entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OutboxStatus {
    Pending,
    InFlight,
    Delivered,
    FailedDefinitive,
    NeedsReconcile,
}

/// Tier-0 durable outbox record persisted prior to outbound transmission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxEntry {
    pub id: String,
    pub session_id: String,
    pub lane: WriteLane,
    pub payload_json: String,
    pub attempt: Attempt,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub status: OutboxStatus,
    pub last_error: Option<WireError>,
}

impl OutboxEntry {
    /// Applies a [`WireError`] outcome to this outbox record, marking definitive
    /// failures as `FailedDefinitive` and transient/intercepted failures as
    /// `NeedsReconcile` so user prompts are never silently dropped.
    pub fn record_wire_error(&mut self, error: WireError, now_ms: u64) {
        self.updated_at_ms = now_ms;
        self.status = if error.failed_for_sure() {
            OutboxStatus::FailedDefinitive
        } else {
            OutboxStatus::NeedsReconcile
        };
        self.last_error = Some(error);
    }
}
