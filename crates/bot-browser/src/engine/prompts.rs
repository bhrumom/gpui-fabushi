//! Explicit state machines for a browser tab's in-pane prompts, permissions, HTTP auth,
//! pop-up blocking, and refused-navigation notices with 500 ms input activation guard
//! matching OpenCode (`prompts/mod.rs`, `prompts/store.rs`, `refusal.luau`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::engine::protocol::{
    AuthChallenge, ContextKind, DialogKind, PageDialog, PermissionKind, PermissionPrompt,
};

/// How long prompt buttons ignore presses after appearing (`activation-delay.ts`).
pub const ACTIVATION_DELAY_MS: u64 = 500;
/// Repeat scripted dialog threshold.
pub const REPEAT_DIALOG_MS: u64 = 1_000;
/// Maximum text shown from a page dialog.
pub const PROMPT_TEXT_MAX: usize = 2_000;
/// Maximum realm length shown on an HTTP auth prompt.
pub const REALM_TEXT_MAX: usize = 256;
/// How long an agent-driven tab's permission prompt waits before auto-denying.
pub const AGENT_PERMISSION_TIMEOUT_MS: u64 = 20_000;
/// Maximum HTTP auth attempts per `(origin, scheme)` in a visit.
pub const MAX_SIGN_IN_ATTEMPTS: u8 = 3;

/// Whether a prompt's buttons accept presses yet (500 ms clickjacking/in-flight-key guard).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputGuard {
    Guarded { until: Instant },
    Live,
}

impl InputGuard {
    pub fn arm(now: Instant) -> Self {
        Self::Guarded {
            until: now + Duration::from_millis(ACTIVATION_DELAY_MS),
        }
    }

    pub fn is_live(self) -> bool {
        self == Self::Live
    }

    pub fn is_live_at(self, now: Instant) -> bool {
        match self {
            Self::Live => true,
            Self::Guarded { until } => now >= until,
        }
    }

    pub fn wake_at(self) -> Option<Instant> {
        match self {
            Self::Guarded { until } => Some(until),
            Self::Live => None,
        }
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        if let Self::Guarded { until } = *self {
            if now >= until {
                *self = Self::Live;
                return true;
            }
        }
        false
    }
}

/// Strips control and bidirectional reordering characters and bounds length.
pub fn sanitize_prompt_text(text: &str, max: usize) -> String {
    text.chars()
        .filter(|&c| {
            let n = c as u32;
            !matches!(
                n,
                0x00..=0x08
                    | 0x0b..=0x1f
                    | 0x7f..=0x9f
                    | 0x061c
                    | 0x200e
                    | 0x200f
                    | 0x202a..=0x202e
                    | 0x2066..=0x2069
                    | 0xfeff
            )
        })
        .take(max)
        .collect()
}

/// Single-line sanitization for auth realms, hostnames, and origins.
pub fn sanitize_single_line_prompt(text: &str, max: usize) -> String {
    sanitize_prompt_text(text, max)
        .chars()
        .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteSetting {
    Allow,
    Block,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteDecision {
    pub origin: String,
    pub permission: PermissionKind,
    pub setting: SiteSetting,
}

/// Whether `origin` is a secure context eligible for site permissions (`https:` or loopback `http:`).
pub fn trustworthy_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    let Some(norm) = browser_policy::destination_origin(trimmed) else {
        return false;
    };
    let Some((scheme, rest)) = norm.split_once("://") else {
        return false;
    };
    if scheme.eq_ignore_ascii_case("https") {
        return true;
    }
    if !scheme.eq_ignore_ascii_case("http") {
        return false;
    }
    let host = if rest.starts_with('[') {
        rest.split_once(']').map_or(rest, |(h, _)| &rest[..=h.len()])
    } else {
        rest.split(':').next().unwrap_or(rest)
    };
    browser_policy::loopback_host(host)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionScope {
    Profile,
    Session(String),
    VisitOnly,
}

impl PermissionScope {
    pub fn from_context(context: &ContextKind) -> Self {
        match context {
            ContextKind::Default => Self::Profile,
            ContextKind::RemoteServer { server_id, .. } => {
                let sid = server_id.trim();
                if sid.is_empty() {
                    Self::VisitOnly
                } else {
                    Self::Session(sid.to_owned())
                }
            }
            ContextKind::FingerprintProfile { profile_id, .. } => {
                let pid = profile_id.trim();
                if pid.is_empty() {
                    Self::VisitOnly
                } else {
                    Self::Session(format!("profile:{pid}"))
                }
            }
            ContextKind::Preview { .. } | ContextKind::Artifact { .. } | ContextKind::Private => {
                Self::VisitOnly
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SitePermissions {
    decisions: Vec<SiteDecision>,
    session_decisions: HashMap<(String, String, PermissionKind), SiteSetting>,
    storage_path: Option<PathBuf>,
}

impl SitePermissions {
    pub fn open(path: impl AsRef<Path>) -> Self {
        let p = path.as_ref().to_path_buf();
        let decisions = std::fs::read_to_string(&p)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<SiteDecision>>(&raw).ok())
            .unwrap_or_default();
        Self {
            decisions,
            session_decisions: HashMap::new(),
            storage_path: Some(p),
        }
    }

    pub fn list(&self) -> &[SiteDecision] {
        &self.decisions
    }

    pub fn list_for_origin(&self, origin: &str) -> Vec<&SiteDecision> {
        self.decisions.iter().filter(|d| d.origin == origin).collect()
    }

    pub fn get(&self, origin: &str, permission: PermissionKind) -> Option<SiteSetting> {
        self.decisions
            .iter()
            .find(|d| d.origin == origin && d.permission == permission)
            .map(|d| d.setting)
    }

    pub fn get_scoped(
        &self,
        scope: &PermissionScope,
        origin: &str,
        permission: PermissionKind,
    ) -> Option<SiteSetting> {
        match scope {
            PermissionScope::Profile => self.get(origin, permission),
            PermissionScope::Session(server_id) => self
                .session_decisions
                .get(&(server_id.clone(), origin.to_owned(), permission))
                .copied(),
            PermissionScope::VisitOnly => None,
        }
    }

    pub fn set(&mut self, origin: String, permission: PermissionKind, setting: SiteSetting) {
        if origin.is_empty() || !trustworthy_origin(&origin) {
            return;
        }
        if let Some(existing) = self
            .decisions
            .iter_mut()
            .find(|d| d.origin == origin && d.permission == permission)
        {
            existing.setting = setting;
        } else {
            self.decisions.push(SiteDecision {
                origin,
                permission,
                setting,
            });
        }
        self.flush();
    }

    pub fn set_scoped(
        &mut self,
        scope: &PermissionScope,
        origin: String,
        permission: PermissionKind,
        setting: SiteSetting,
    ) {
        if origin.is_empty() || !trustworthy_origin(&origin) {
            return;
        }
        match scope {
            PermissionScope::Profile => self.set(origin, permission, setting),
            PermissionScope::Session(server_id) => {
                self.session_decisions
                    .insert((server_id.clone(), origin, permission), setting);
            }
            PermissionScope::VisitOnly => {}
        }
    }

    pub fn remove(&mut self, origin: &str, permission: PermissionKind) {
        let before = self.decisions.len();
        self.decisions
            .retain(|d| !(d.origin == origin && d.permission == permission));
        if self.decisions.len() != before {
            self.flush();
        }
    }

    pub fn clear(&mut self) {
        if !self.decisions.is_empty() {
            self.decisions.clear();
            self.flush();
        }
    }

    pub fn merge_from_sync(&mut self, remote: &[SiteDecision]) -> usize {
        let mut changed = 0usize;
        for dec in remote {
            let origin = dec.origin.trim();
            if origin.is_empty() || !trustworthy_origin(origin) {
                continue;
            }
            if let Some(existing) = self
                .decisions
                .iter_mut()
                .find(|d| d.origin == origin && d.permission == dec.permission)
            {
                if existing.setting != dec.setting {
                    existing.setting = dec.setting;
                    changed += 1;
                }
            } else {
                self.decisions.push(SiteDecision {
                    origin: origin.to_owned(),
                    permission: dec.permission,
                    setting: dec.setting,
                });
                changed += 1;
            }
        }
        if changed > 0 {
            self.flush();
        }
        changed
    }

    fn flush(&self) {
        let Some(ref path) = self.storage_path else {
            return;
        };
        if let Ok(json) = serde_json::to_string(&self.decisions) {
            let _ = crate::engine::write_bytes_atomic(path, json.as_bytes());
        }
    }
}

/// JavaScript dialog gate (`alert`, `confirm`, `prompt`, `beforeunload`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogGate {
    Idle {
        stopped: bool,
        closed_at: Option<Instant>,
    },
    Open {
        dialog: PageDialog,
        queue: VecDeque<PageDialog>,
        repeat: bool,
        input: InputGuard,
    },
}

impl Default for DialogGate {
    fn default() -> Self {
        Self::Idle {
            stopped: false,
            closed_at: None,
        }
    }
}

impl DialogGate {
    pub fn open(&self) -> Option<&PageDialog> {
        match self {
            Self::Open { dialog, .. } => Some(dialog),
            Self::Idle { .. } => None,
        }
    }

    pub fn armed(&self) -> bool {
        matches!(self, Self::Open { input, .. } if input.is_live_at(Instant::now()))
    }

    pub fn repeat(&self) -> bool {
        matches!(self, Self::Open { repeat: true, .. })
    }

    pub fn waiting_count(&self) -> usize {
        match self {
            Self::Open { queue, .. } => queue.len(),
            Self::Idle { .. } => 0,
        }
    }

    pub fn opened(&mut self, mut dialog: PageDialog, now: Instant) -> Option<(u64, bool, String)> {
        let scripted = dialog.kind != DialogKind::Leave;
        dialog.message = sanitize_prompt_text(&dialog.message, PROMPT_TEXT_MAX);
        dialog.default_text = sanitize_prompt_text(&dialog.default_text, PROMPT_TEXT_MAX);
        match self {
            Self::Idle { stopped: true, .. } if scripted => {
                Some((dialog.id, false, String::new()))
            }
            Self::Idle { closed_at, .. } => {
                let repeat = scripted
                    && closed_at.is_some_and(|at| {
                        now.saturating_duration_since(at)
                            <= Duration::from_millis(REPEAT_DIALOG_MS)
                    });
                *self = Self::Open {
                    dialog,
                    queue: VecDeque::new(),
                    repeat,
                    input: InputGuard::arm(now),
                };
                None
            }
            Self::Open { queue, .. } => {
                queue.push_back(dialog);
                None
            }
        }
    }

    pub fn answer(
        &mut self,
        id: u64,
        accept: bool,
        text: String,
        stop: bool,
        now: Instant,
    ) -> Vec<(u64, bool, String)> {
        let Self::Open {
            dialog,
            queue,
            repeat,
            ..
        } = self
        else {
            return Vec::new();
        };
        if dialog.id != id {
            return Vec::new();
        }
        let kind = dialog.kind;
        let was_repeat = *repeat;
        let stopped = stop && was_repeat && kind != DialogKind::Leave;
        let reply = if kind == DialogKind::Prompt && accept {
            text
        } else {
            String::new()
        };
        let mut replies = vec![(id, accept, reply)];
        let mut remaining = std::mem::take(queue);
        let closed_at = (kind != DialogKind::Leave).then_some(now);
        while let Some(next) = remaining.pop_front() {
            if stopped && next.kind != DialogKind::Leave {
                replies.push((next.id, false, String::new()));
                continue;
            }
            let next_repeat = next.kind != DialogKind::Leave && closed_at.is_some();
            *self = Self::Open {
                dialog: next,
                queue: remaining,
                repeat: next_repeat,
                input: InputGuard::arm(now),
            };
            return replies;
        }
        *self = Self::Idle { stopped, closed_at };
        replies
    }

    pub fn on_document_committed(&mut self) {
        if let Self::Idle { stopped, closed_at } = self {
            *stopped = false;
            *closed_at = None;
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        match self {
            Self::Open { input, .. } => input.tick(now),
            Self::Idle { .. } => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionDecision {
    AllowOnce,
    AllowAlways,
    BlockOnce,
    BlockAlways,
    Dismiss,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedPermission {
    pub key: String,
    pub request: PermissionPrompt,
    pub extra_ids: Vec<u64>,
    pub asked: u32,
    pub agent_driven: bool,
    pub input: InputGuard,
    pub expires_at: Option<Instant>,
}

impl QueuedPermission {
    pub fn all_ids(&self) -> Vec<u64> {
        let mut ids = Vec::with_capacity(1 + self.extra_ids.len());
        ids.push(self.request.id);
        ids.extend_from_slice(&self.extra_ids);
        ids
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum PermissionGate {
    #[default]
    Idle,
    Prompting {
        queue: VecDeque<QueuedPermission>,
    },
}

fn permission_key(request: &PermissionPrompt, agent_driven: bool) -> String {
    let mut key = request.origin.clone();
    key.push('\n');
    for (i, kind) in request.kinds.iter().enumerate() {
        if i > 0 {
            key.push(',');
        }
        key.push_str(kind.as_str());
    }
    if agent_driven {
        key.push_str("\nagent");
    }
    key
}

impl PermissionGate {
    pub fn active(&self) -> Option<&QueuedPermission> {
        match self {
            Self::Prompting { queue } => queue.front(),
            Self::Idle => None,
        }
    }

    pub fn armed(&self) -> bool {
        self.active()
            .is_some_and(|q| q.input.is_live_at(Instant::now()))
    }

    pub fn waiting_count(&self) -> usize {
        match self {
            Self::Prompting { queue } => queue.len().saturating_sub(1),
            Self::Idle => 0,
        }
    }

    pub fn evaluate(
        &mut self,
        request: PermissionPrompt,
        agent_driven: bool,
        scope: &PermissionScope,
        kept: &SitePermissions,
        visit: &HashMap<(String, PermissionKind), SiteSetting>,
        now: Instant,
    ) -> Option<(bool, bool, bool)> {
        if request.kinds.is_empty()
            || request.origin != request.top_origin
            || !trustworthy_origin(&request.origin)
        {
            return Some((false, true, false));
        }
        let is_profile = matches!(scope, PermissionScope::Profile);
        let mut all_allowed = true;
        let mut all_kept = true;
        for &kind in &request.kinds {
            let kept_val = kept.get_scoped(scope, &request.origin, kind);
            let visit_val = visit.get(&(request.origin.clone(), kind)).copied();
            if kept_val == Some(SiteSetting::Block) {
                return Some((false, !is_profile, is_profile));
            }
            if visit_val == Some(SiteSetting::Block) {
                return Some((false, true, false));
            }
            if kept_val != Some(SiteSetting::Allow) {
                all_kept = false;
            }
            let allowed = if agent_driven {
                false
            } else {
                kept_val == Some(SiteSetting::Allow) || visit_val == Some(SiteSetting::Allow)
            };
            if !allowed {
                all_allowed = false;
            }
        }
        if all_allowed {
            return Some((true, false, all_kept && is_profile));
        }
        let key = permission_key(&request, agent_driven);
        let expires_at = agent_driven
            .then(|| now + Duration::from_millis(AGENT_PERMISSION_TIMEOUT_MS));
        match self {
            Self::Idle => {
                let mut queue = VecDeque::new();
                queue.push_back(QueuedPermission {
                    key,
                    request,
                    extra_ids: Vec::new(),
                    asked: 1,
                    agent_driven,
                    input: InputGuard::arm(now),
                    expires_at,
                });
                *self = Self::Prompting { queue };
            }
            Self::Prompting { queue } => {
                if let Some(item) = queue.iter_mut().find(|q| q.key == key) {
                    item.extra_ids.push(request.id);
                    item.asked = item.asked.saturating_add(1);
                } else {
                    queue.push_back(QueuedPermission {
                        key,
                        request,
                        extra_ids: Vec::new(),
                        asked: 1,
                        agent_driven,
                        input: InputGuard::arm(now),
                        expires_at,
                    });
                }
            }
        }
        None
    }

    pub fn take_active(&mut self, id: u64, now: Instant) -> Option<(QueuedPermission, Vec<u64>)> {
        let Self::Prompting { queue } = self else {
            return None;
        };
        if queue.front().is_none_or(|q| q.request.id != id) {
            return None;
        }
        let item = queue.pop_front()?;
        let ids = item.all_ids();
        if let Some(next) = queue.front_mut() {
            next.input = InputGuard::arm(now);
        } else {
            *self = Self::Idle;
        }
        Some((item, ids))
    }

    pub fn dismiss_by_id(&mut self, id: u64, now: Instant) -> bool {
        let Self::Prompting { queue } = self else {
            return false;
        };
        let mut changed = false;
        let mut remove_idx = None;
        for (idx, item) in queue.iter_mut().enumerate() {
            if item.request.id == id {
                changed = true;
                if let Some(next_id) = item.extra_ids.first().copied() {
                    item.extra_ids.remove(0);
                    item.request.id = next_id;
                } else {
                    remove_idx = Some(idx);
                }
                break;
            }
            if let Some(pos) = item.extra_ids.iter().position(|&eid| eid == id) {
                item.extra_ids.remove(pos);
                changed = true;
                break;
            }
        }
        if let Some(idx) = remove_idx {
            queue.remove(idx);
            if queue.is_empty() {
                *self = Self::Idle;
            } else if idx == 0 {
                if let Some(next) = queue.front_mut() {
                    next.input = InputGuard::arm(now);
                }
            }
        }
        changed
    }

    pub fn tick(&mut self, now: Instant) -> (bool, Vec<u64>) {
        let Self::Prompting { queue } = self else {
            return (false, Vec::new());
        };
        let mut expired = Vec::new();
        let mut head_changed = false;
        let mut idx = 0;
        while idx < queue.len() {
            if queue[idx].expires_at.is_some_and(|exp| now >= exp) {
                if let Some(item) = queue.remove(idx) {
                    if idx == 0 {
                        head_changed = true;
                    }
                    expired.extend(item.all_ids());
                }
            } else {
                idx += 1;
            }
        }
        if queue.is_empty() {
            *self = Self::Idle;
            return (!expired.is_empty(), expired);
        }
        let mut changed = !expired.is_empty();
        if let Some(head) = queue.front_mut() {
            if head_changed {
                head.input = InputGuard::arm(now);
            } else {
                changed |= head.input.tick(now);
            }
        }
        (changed, expired)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedAuth {
    pub key: String,
    pub challenge: AuthChallenge,
    pub extra_ids: Vec<u64>,
    pub attempt: u8,
    pub asked: u32,
    pub input: InputGuard,
}

impl QueuedAuth {
    pub fn all_ids(&self) -> Vec<u64> {
        let mut ids = Vec::with_capacity(1 + self.extra_ids.len());
        ids.push(self.challenge.id);
        ids.extend_from_slice(&self.extra_ids);
        ids
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum AuthGate {
    #[default]
    Idle,
    Prompting {
        queue: VecDeque<QueuedAuth>,
    },
}

impl AuthGate {
    pub fn active(&self) -> Option<&QueuedAuth> {
        match self {
            Self::Prompting { queue } => queue.front(),
            Self::Idle => None,
        }
    }

    pub fn armed(&self) -> bool {
        self.active()
            .is_some_and(|a| a.input.is_live_at(Instant::now()))
    }

    pub fn failed(&self) -> bool {
        self.active().is_some_and(|a| a.attempt > 1)
    }

    pub fn push(&mut self, key: String, mut challenge: AuthChallenge, attempt: u8, now: Instant) {
        challenge.realm = sanitize_single_line_prompt(&challenge.realm, REALM_TEXT_MAX);
        match self {
            Self::Idle => {
                let mut queue = VecDeque::new();
                queue.push_back(QueuedAuth {
                    key,
                    challenge,
                    extra_ids: Vec::new(),
                    attempt,
                    asked: 1,
                    input: InputGuard::arm(now),
                });
                *self = Self::Prompting { queue };
            }
            Self::Prompting { queue } => {
                if let Some((idx, item)) =
                    queue.iter_mut().enumerate().find(|(_, a)| a.key == key)
                {
                    item.extra_ids.push(challenge.id);
                    item.attempt = item.attempt.max(attempt);
                    item.asked = item.asked.saturating_add(1);
                    if idx == 0 {
                        item.input = InputGuard::arm(now);
                    }
                } else {
                    queue.push_back(QueuedAuth {
                        key,
                        challenge,
                        extra_ids: Vec::new(),
                        attempt,
                        asked: 1,
                        input: InputGuard::arm(now),
                    });
                }
            }
        }
    }

    pub fn take_active(&mut self, id: u64, now: Instant) -> Option<(QueuedAuth, Vec<u64>)> {
        let Self::Prompting { queue } = self else {
            return None;
        };
        if queue.front().is_none_or(|a| a.challenge.id != id) {
            return None;
        }
        let item = queue.pop_front()?;
        let ids = item.all_ids();
        if let Some(next) = queue.front_mut() {
            next.input = InputGuard::arm(now);
        } else {
            *self = Self::Idle;
        }
        Some((item, ids))
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        match self {
            Self::Prompting { queue } => queue.front_mut().is_some_and(|a| a.input.tick(now)),
            Self::Idle => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum PopupGate {
    #[default]
    Idle,
    Blocked {
        url: String,
        count: u32,
        input: InputGuard,
    },
}

impl PopupGate {
    pub fn blocked(&self) -> Option<(&str, u32, bool)> {
        match self {
            Self::Blocked { url, count, input } => {
                Some((url.as_str(), *count, input.is_live_at(Instant::now())))
            }
            Self::Idle => None,
        }
    }

    pub fn record(&mut self, url: String, now: Instant) {
        let count = match self {
            Self::Blocked { count, .. } => count.saturating_add(1),
            Self::Idle => 1,
        };
        *self = Self::Blocked {
            url,
            count,
            input: InputGuard::arm(now),
        };
    }

    pub fn take_url_if_armed(&mut self, now: Instant) -> Option<String> {
        match self {
            Self::Blocked { url, input, .. } if input.is_live_at(now) => {
                let u = url.clone();
                *self = Self::Idle;
                Some(u)
            }
            _ => None,
        }
    }

    pub fn dismiss(&mut self) -> bool {
        let had = !matches!(self, Self::Idle);
        *self = Self::Idle;
        had
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        match self {
            Self::Blocked { input, .. } => input.tick(now),
            Self::Idle => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalLinkAction {
    Open,
    Copy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusalNotice {
    pub token: u64,
    pub code: String,
    pub origin: String,
    pub target: Option<String>,
    pub action: Option<ExternalLinkAction>,
    pub input: InputGuard,
}

impl RefusalNotice {
    pub fn new(
        token: u64,
        code: impl Into<String>,
        origin: impl Into<String>,
        target: Option<String>,
        now: Instant,
    ) -> Self {
        let action = target.as_deref().and_then(|url| {
            match browser_policy::classify_app_link(url, browser_policy::AppSchemeSource::Page) {
                Some(
                    browser_policy::AppSchemeAction::Open | browser_policy::AppSchemeAction::Mail,
                ) => Some(ExternalLinkAction::Open),
                Some(browser_policy::AppSchemeAction::Copy) => Some(ExternalLinkAction::Copy),
                None => None,
            }
        });
        Self {
            token,
            code: code.into(),
            origin: origin.into(),
            target,
            action,
            input: InputGuard::arm(now),
        }
    }

    pub fn is_armed(&self) -> bool {
        self.input.is_live_at(Instant::now())
    }
}

#[derive(Clone, Debug, Default)]
pub struct TabPromptState {
    pub agent_driven: bool,
    pub dialog: DialogGate,
    pub permission: PermissionGate,
    pub auth: AuthGate,
    pub popup: PopupGate,
    pub refusal: Option<RefusalNotice>,
    pub visit_permissions: HashMap<(String, PermissionKind), SiteSetting>,
    pub auth_attempts: HashMap<String, u8>,
    pub auth_dismissed: HashSet<String>,
    pub document: u64,
}

impl TabPromptState {
    pub fn has_blocking_modal(&self) -> bool {
        self.dialog.open().is_some() || self.auth.active().is_some()
    }

    pub fn on_snapshot_document(&mut self, snap_doc: u64) {
        if snap_doc > 0 && snap_doc != self.document {
            if self.document > 0 {
                self.dialog.on_document_committed();
            }
            self.document = snap_doc;
        }
    }

    pub fn tick(&mut self, now: Instant) -> (bool, Vec<u64>) {
        let mut changed = false;
        changed |= self.dialog.tick(now);
        let (p_changed, expired_perms) = self.permission.tick(now);
        changed |= p_changed;
        changed |= self.auth.tick(now);
        changed |= self.popup.tick(now);
        if let Some(ref mut r) = self.refusal {
            changed |= r.input.tick(now);
        }
        (changed, expired_perms)
    }

    pub fn reset_for_engine(&mut self) {
        self.dialog.reset();
        self.permission = PermissionGate::Idle;
        self.auth = AuthGate::Idle;
        self.popup = PopupGate::Idle;
        self.document = 0;
    }
}
