//! State-bound transactional Computer-Use optimistic concurrency (`StateTransactionRegistry`),
//! process-keyed HMAC-SHA256 [`OpaqueIdAuthority`], canonical 13-refresh / 6-correct admission
//! rejection codes, and crash-safe [`MutationIdempotencyLedger`].
//!
//! Security & consistency invariants:
//! - Process restarts mint a fresh 256-bit HMAC secret & `svc_` instance ID, invalidating all
//!   pre-restart `state_id` / `root_id` handles deterministically (`wrong_service_instance`).
//! - Every mutating transaction must present an unexpired `state_id` whose `resource_epoch`
//!   matches the resource's current monotonic epoch (`EpochPolicy::Equal`), rejecting stale
//!   queued actions with `409 state_stale` before native OS dispatch.
//! - Every idempotency key binds `(scope, route, canonical_request_sha256, service_instance_id)`:
//!   exact retries return the cached response; mismatched retries fail with `idempotency_conflict`;
//!   crashed owners leave a non-retryable `OwnerLostTombstone` (`idempotency_owner_lost`) so
//!   network retries never cause duplicate side effects.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

/// Default TTL for retained visual and semantic observation states (30 seconds).
pub const DEFAULT_STATE_TTL_MS: i64 = 30_000;
/// Maximum retained visual states across a process.
pub const MAX_VISUAL_STATES_GLOBAL: usize = 64;
/// Maximum retained semantic states across a process.
pub const MAX_SEMANTIC_STATES_GLOBAL: usize = 128;
/// Default TTL for idempotency receipts (10 minutes).
pub const DEFAULT_IDEMPOTENCY_TTL_MS: i64 = 600_000;
/// Maximum retained idempotency records before FIFO eviction.
pub const MAX_IDEMPOTENCY_RECORDS: usize = 10_000;
/// Maximum actions permitted inside a single state-bound transaction batch.
pub const MAX_STATE_TXN_ACTIONS: usize = 20;

/// Canonical refresh-class admission rejection codes (re-observe without marking action uncertain).
pub const REFRESH_ADMISSION_CODES: &[&str] = &[
    "state_not_found",
    "state_stale",
    "state_expired",
    "wrong_service_instance",
    "root_not_found",
    "root_gone",
    "target_gone",
    "visual_target_stale",
    "visual_geometry_changed",
    "native_look_stale",
    "visual_target_occluded",
    "visual_focus_precondition_failed",
    "target_ambiguous",
];

/// Canonical correction-class admission rejection codes (fix request arguments before dispatch).
pub const CORRECT_ADMISSION_CODES: &[&str] = &[
    "invalid_request",
    "invalid_target",
    "validation_error",
    "mixed_expectation_placement",
    "continuation_mismatch",
    "unsupported_capability",
];

/// Recovery class distinguishing stale-state refreshes from request-shape corrections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionRejectionClass {
    Refresh,
    Correct,
    Conflict,
    NonRetryableUncertain,
}

/// Classifies a canonical CUA admission error code into `Refresh` vs `Correct`.
pub fn classify_admission_error_code(code: &str) -> Option<AdmissionRejectionClass> {
    let lower = code.trim().to_ascii_lowercase();
    if REFRESH_ADMISSION_CODES.contains(&lower.as_str()) {
        return Some(AdmissionRejectionClass::Refresh);
    }
    if CORRECT_ADMISSION_CODES.contains(&lower.as_str()) {
        return Some(AdmissionRejectionClass::Correct);
    }
    match lower.as_str() {
        "idempotency_conflict" => Some(AdmissionRejectionClass::Conflict),
        "idempotency_owner_lost" => Some(AdmissionRejectionClass::NonRetryableUncertain),
        _ => None,
    }
}

/// Observation lane (visual pixel space vs semantic accessibility tree).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateLane {
    Visual,
    Semantic,
}

/// Kind prefix minted by [`OpaqueIdAuthority`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpaqueIdKind {
    Service,
    State,
    Root,
    Transaction,
    Request,
    Artifact,
}

impl OpaqueIdKind {
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Service => "svc_",
            Self::State => "state_",
            Self::Root => "root_",
            Self::Transaction => "txn_",
            Self::Request => "req_",
            Self::Artifact => "artifact_",
        }
    }
}

/// Process-keyed HMAC-SHA256 opaque ID minter & verifier.
///
/// Format: `<prefix><base64url(10B entropy || 8B big-endian counter || 18B HMAC-SHA256)>`.
pub struct OpaqueIdAuthority {
    secret: Zeroizing<[u8; 32]>,
    counter: AtomicU64,
    service_instance_id: String,
}

impl Default for OpaqueIdAuthority {
    fn default() -> Self {
        Self::new()
    }
}

impl OpaqueIdAuthority {
    pub fn new() -> Self {
        let mut key = Zeroizing::new([0u8; 32]);
        let _ = getrandom::getrandom(&mut key[..]);
        let mut authority = Self {
            secret: key,
            counter: AtomicU64::new(1),
            service_instance_id: String::new(),
        };
        authority.service_instance_id = authority.mint(OpaqueIdKind::Service, "host");
        authority
    }

    pub fn service_instance_id(&self) -> &str {
        &self.service_instance_id
    }

    /// Mints an authenticated opaque identifier bound to `(kind, service_instance_id, scope)`.
    pub fn mint(&self, kind: OpaqueIdKind, scope: &str) -> String {
        let mut entropy = [0u8; 10];
        let _ = getrandom::getrandom(&mut entropy);
        let seq = self.counter.fetch_add(1, Ordering::Relaxed).to_be_bytes();
        let mut nonce = [0u8; 18];
        nonce[..10].copy_from_slice(&entropy);
        nonce[10..18].copy_from_slice(&seq);

        let tag = self.compute_tag(kind, scope, &nonce);
        let mut payload = [0u8; 36];
        payload[..18].copy_from_slice(&nonce);
        payload[18..36].copy_from_slice(&tag);
        format!("{}{}", kind.prefix(), URL_SAFE_NO_PAD.encode(payload))
    }

    /// Verifies that `id` was minted by THIS process instance for `(kind, scope)`.
    pub fn verify(&self, kind: OpaqueIdKind, scope: &str, id: &str) -> bool {
        let Some(rest) = id.strip_prefix(kind.prefix()) else {
            return false;
        };
        let Ok(raw) = URL_SAFE_NO_PAD.decode(rest.as_bytes()) else {
            return false;
        };
        if raw.len() != 36 {
            return false;
        }
        let expected = self.compute_tag(kind, scope, &raw[..18]);
        expected.ct_eq(&raw[18..36]).into()
    }

    fn compute_tag(&self, kind: OpaqueIdKind, scope: &str, nonce: &[u8]) -> [u8; 18] {
        let mut mac = HmacSha256::new_from_slice(&self.secret[..]).expect("HMAC key len");
        mac.update(b"fabushi-computer-id-v1\0");
        mac.update(kind.prefix().as_bytes());
        mac.update(b"\0");
        mac.update(self.service_instance_id.as_bytes());
        mac.update(b"\0");
        mac.update(scope.as_bytes());
        mac.update(b"\0");
        mac.update(nonce);
        let full = mac.finalize().into_bytes();
        let mut out = [0u8; 18];
        out.copy_from_slice(&full[..18]);
        out
    }
}

/// Immutable header attached to every retained visual or semantic CUA observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateHeader {
    pub state_id: String,
    pub lane: StateLane,
    pub root_id: String,
    pub root_generation: u64,
    pub resource_key: String,
    pub resource_epoch: u64,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub service_instance_id: String,
}

/// Errors emitted during state-bound admission and epoch reconciliation.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum StateTxnError {
    #[error("wrong_service_instance: state `{state_id}` belongs to another service instance")]
    WrongServiceInstance { state_id: String },
    #[error("state_not_found: observation state `{state_id}` does not exist")]
    StateNotFound { state_id: String },
    #[error("state_expired: observation state `{state_id}` expired")]
    StateExpired { state_id: String },
    #[error("state_stale: resource `{resource_key}` advanced from epoch {expected} to {current}")]
    StateStale {
        resource_key: String,
        expected: u64,
        current: u64,
    },
    #[error("root_gone: root `{root_id}` generation changed ({expected} != {current})")]
    RootGone {
        root_id: String,
        expected: u64,
        current: u64,
    },
    #[error("invalid_request: {reason}")]
    InvalidRequest { reason: String },
    #[error("idempotency_conflict: key `{key}` bound to a different request payload or route")]
    IdempotencyConflict { key: String },
    #[error("idempotency_owner_lost: prior owner for key `{key}` crashed before completion")]
    IdempotencyOwnerLost { key: String },
}

impl StateTxnError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::WrongServiceInstance { .. } => "wrong_service_instance",
            Self::StateNotFound { .. } => "state_not_found",
            Self::StateExpired { .. } => "state_expired",
            Self::StateStale { .. } => "state_stale",
            Self::RootGone { .. } => "root_gone",
            Self::InvalidRequest { .. } => "invalid_request",
            Self::IdempotencyConflict { .. } => "idempotency_conflict",
            Self::IdempotencyOwnerLost { .. } => "idempotency_owner_lost",
        }
    }

    pub fn rejection_class(&self) -> AdmissionRejectionClass {
        classify_admission_error_code(self.code()).unwrap_or(AdmissionRejectionClass::Correct)
    }
}

/// Accepted state-bound transaction lease ready for physical/semantic dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmittedStateTransaction {
    pub txn_id: String,
    pub state_id: String,
    pub lane: StateLane,
    pub resource_key: String,
    pub expected_epoch: u64,
    pub action_count: usize,
}

#[derive(Debug, Default)]
struct RegistryInner {
    visual_order: VecDeque<String>,
    semantic_order: VecDeque<String>,
    states: HashMap<String, (String, StateHeader)>,
    root_generations: HashMap<String, u64>,
    resource_epochs: HashMap<String, u64>,
}

/// Optimistic concurrency registry binding observations (`state_id`) to monotonic `resource_epoch`.
pub struct StateTransactionRegistry {
    authority: OpaqueIdAuthority,
    ttl_ms: i64,
    inner: Mutex<RegistryInner>,
}

impl Default for StateTransactionRegistry {
    fn default() -> Self {
        Self::new(DEFAULT_STATE_TTL_MS)
    }
}

impl StateTransactionRegistry {
    pub fn new(ttl_ms: i64) -> Self {
        Self {
            authority: OpaqueIdAuthority::new(),
            ttl_ms: ttl_ms.max(1_000),
            inner: Mutex::new(RegistryInner::default()),
        }
    }

    pub fn service_instance_id(&self) -> &str {
        self.authority.service_instance_id()
    }

    /// Registers a new visual or semantic observation and returns its authenticated [`StateHeader`].
    pub fn record_observation(
        &self,
        scope: &str,
        lane: StateLane,
        root_id: &str,
        resource_key: &str,
    ) -> StateHeader {
        let now = Utc::now().timestamp_millis();
        let state_id = self.authority.mint(OpaqueIdKind::State, scope);
        let mut guard = self.inner.lock();
        let root_generation = *guard
            .root_generations
            .entry(root_id.to_string())
            .or_insert(1);
        let resource_epoch = *guard
            .resource_epochs
            .entry(resource_key.to_string())
            .or_insert(1);
        let header = StateHeader {
            state_id: state_id.clone(),
            lane,
            root_id: root_id.to_string(),
            root_generation,
            resource_key: resource_key.to_string(),
            resource_epoch,
            created_at_ms: now,
            expires_at_ms: now.saturating_add(self.ttl_ms),
            service_instance_id: self.authority.service_instance_id().to_string(),
        };

        let (order, cap) = match lane {
            StateLane::Visual => (&mut guard.visual_order, MAX_VISUAL_STATES_GLOBAL),
            StateLane::Semantic => (&mut guard.semantic_order, MAX_SEMANTIC_STATES_GLOBAL),
        };
        let mut evicted = Vec::new();
        while order.len() >= cap {
            if let Some(old_id) = order.pop_front() {
                evicted.push(old_id);
            } else {
                break;
            }
        }
        order.push_back(state_id.clone());
        for old_id in evicted {
            guard.states.remove(&old_id);
        }
        guard.states.insert(state_id, (scope.to_string(), header.clone()));
        header
    }

    /// Retires or increments `root_id`'s generation (e.g. window closed/recreated), invalidating
    /// any previously captured states for that root.
    pub fn bump_root_generation(&self, root_id: &str) -> u64 {
        let mut guard = self.inner.lock();
        let entry = guard.root_generations.entry(root_id.to_string()).or_insert(1);
        *entry = entry.saturating_add(1);
        *entry
    }

    /// Admits a state-bound action batch (1..=20 same-lane actions) against `state_id`.
    pub fn admit_transaction(
        &self,
        scope: &str,
        state_id: &str,
        requested_lane: StateLane,
        action_count: usize,
    ) -> Result<AdmittedStateTransaction, StateTxnError> {
        if action_count == 0 || action_count > MAX_STATE_TXN_ACTIONS {
            return Err(StateTxnError::InvalidRequest {
                reason: format!("action_count ({action_count}) must be in 1..={MAX_STATE_TXN_ACTIONS}"),
            });
        }
        if !self.authority.verify(OpaqueIdKind::State, scope, state_id) {
            // Distinguish foreign/post-restart service instance IDs from unknown random strings.
            if state_id.starts_with(OpaqueIdKind::State.prefix()) {
                return Err(StateTxnError::WrongServiceInstance {
                    state_id: state_id.to_string(),
                });
            }
            return Err(StateTxnError::StateNotFound {
                state_id: state_id.to_string(),
            });
        }

        let now = Utc::now().timestamp_millis();
        let guard = self.inner.lock();
        let Some((owner_scope, header)) = guard.states.get(state_id) else {
            return Err(StateTxnError::StateNotFound {
                state_id: state_id.to_string(),
            });
        };
        if owner_scope != scope {
            return Err(StateTxnError::StateNotFound {
                state_id: state_id.to_string(),
            });
        }
        if now > header.expires_at_ms {
            return Err(StateTxnError::StateExpired {
                state_id: state_id.to_string(),
            });
        }
        if header.lane != requested_lane {
            return Err(StateTxnError::InvalidRequest {
                reason: format!(
                    "lane mismatch: state `{state_id}` is {:?}, requested {:?}",
                    header.lane, requested_lane
                ),
            });
        }
        let live_root_gen = guard.root_generations.get(&header.root_id).copied().unwrap_or(0);
        if live_root_gen != header.root_generation {
            return Err(StateTxnError::RootGone {
                root_id: header.root_id.clone(),
                expected: header.root_generation,
                current: live_root_gen,
            });
        }
        let current_epoch = guard
            .resource_epochs
            .get(&header.resource_key)
            .copied()
            .unwrap_or(0);
        if current_epoch != header.resource_epoch {
            return Err(StateTxnError::StateStale {
                resource_key: header.resource_key.clone(),
                expected: header.resource_epoch,
                current: current_epoch,
            });
        }

        Ok(AdmittedStateTransaction {
            txn_id: self.authority.mint(OpaqueIdKind::Transaction, scope),
            state_id: header.state_id.clone(),
            lane: header.lane,
            resource_key: header.resource_key.clone(),
            expected_epoch: header.resource_epoch,
            action_count,
        })
    }

    /// Atomically verifies `expected_epoch == current_epoch` at commit time and advances the
    /// resource epoch (`before -> before + 1`) so concurrent stale transactions fail closed.
    pub fn commit_mutation(&self, txn: &AdmittedStateTransaction) -> Result<u64, StateTxnError> {
        let mut guard = self.inner.lock();
        let current = guard
            .resource_epochs
            .entry(txn.resource_key.clone())
            .or_insert(1);
        if *current != txn.expected_epoch {
            return Err(StateTxnError::StateStale {
                resource_key: txn.resource_key.clone(),
                expected: txn.expected_epoch,
                current: *current,
            });
        }
        *current = current.saturating_add(1);
        Ok(*current)
    }
}

/// Lifecycle state of an idempotency key entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum IdempotencyEntryState {
    InFlight,
    Completed { response: Value },
    OwnerLostTombstone,
}

#[derive(Debug, Clone)]
struct IdempotencyRecord {
    route: String,
    request_sha256: String,
    service_instance_id: String,
    expires_at_ms: i64,
    state: IdempotencyEntryState,
}

/// Outcome of reserving an idempotency key prior to native action dispatch.
#[derive(Debug, Clone, PartialEq)]
pub enum IdempotencyReserveOutcome {
    Acquired,
    Replayed(Value),
    AlreadyInFlight,
}

/// Bounded in-memory idempotency & crash-tombstone ledger preventing duplicate side effects.
pub struct MutationIdempotencyLedger {
    service_instance_id: String,
    ttl_ms: i64,
    inner: Mutex<(VecDeque<String>, HashMap<String, IdempotencyRecord>)>,
}

impl MutationIdempotencyLedger {
    pub fn new(service_instance_id: impl Into<String>, ttl_ms: i64) -> Self {
        Self {
            service_instance_id: service_instance_id.into(),
            ttl_ms: ttl_ms.max(1_000),
            inner: Mutex::new((VecDeque::new(), HashMap::new())),
        }
    }

    fn composite_key(scope: &str, key: &str) -> String {
        format!("{scope}\0{key}")
    }

    /// Reserves `(scope, key)` bound to `(route, request_sha256, service_instance_id)`.
    pub fn reserve(
        &self,
        scope: &str,
        key: &str,
        route: &str,
        request_sha256: &str,
    ) -> Result<IdempotencyReserveOutcome, StateTxnError> {
        let now = Utc::now().timestamp_millis();
        let composite = Self::composite_key(scope, key);
        let mut guard = self.inner.lock();
        if let Some(existing) = guard.1.get(&composite) {
            if now <= existing.expires_at_ms {
                if existing.route != route
                    || existing.request_sha256 != request_sha256
                    || existing.service_instance_id != self.service_instance_id
                {
                    return Err(StateTxnError::IdempotencyConflict {
                        key: key.to_string(),
                    });
                }
                return match &existing.state {
                    IdempotencyEntryState::Completed { response } => {
                        Ok(IdempotencyReserveOutcome::Replayed(response.clone()))
                    }
                    IdempotencyEntryState::InFlight => Ok(IdempotencyReserveOutcome::AlreadyInFlight),
                    IdempotencyEntryState::OwnerLostTombstone => {
                        Err(StateTxnError::IdempotencyOwnerLost {
                            key: key.to_string(),
                        })
                    }
                };
            }
        }

        while guard.0.len() >= MAX_IDEMPOTENCY_RECORDS {
            if let Some(old) = guard.0.pop_front() {
                guard.1.remove(&old);
            } else {
                break;
            }
        }
        guard.0.push_back(composite.clone());
        guard.1.insert(
            composite,
            IdempotencyRecord {
                route: route.to_string(),
                request_sha256: request_sha256.to_string(),
                service_instance_id: self.service_instance_id.clone(),
                expires_at_ms: now.saturating_add(self.ttl_ms),
                state: IdempotencyEntryState::InFlight,
            },
        );
        Ok(IdempotencyReserveOutcome::Acquired)
    }

    /// Marks an in-flight reservation completed and caches `response` for exact retries.
    pub fn complete(&self, scope: &str, key: &str, response: Value) {
        let composite = Self::composite_key(scope, key);
        if let Some(rec) = self.inner.lock().1.get_mut(&composite) {
            rec.state = IdempotencyEntryState::Completed { response };
        }
    }

    /// Marks an abandoned/crashed reservation as a non-retryable tombstone so retries never
    /// cause a second native dispatch.
    pub fn mark_owner_lost(&self, scope: &str, key: &str) {
        let composite = Self::composite_key(scope, key);
        if let Some(rec) = self.inner.lock().1.get_mut(&composite) {
            if matches!(rec.state, IdempotencyEntryState::InFlight) {
                rec.state = IdempotencyEntryState::OwnerLostTombstone;
            }
        }
    }
}
