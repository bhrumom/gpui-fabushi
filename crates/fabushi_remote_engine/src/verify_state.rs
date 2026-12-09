//! Tri-state semantic postcondition verification engine (`Satisfied` / `Unsatisfied` / `Unknown`)
//! with bounded polling and stability sampling.
//!
//! Critical invariant: `VerifyOutcome::Unknown` MUST NEVER evaluate to `VerifyOutcome::Satisfied`
//! (even under negation or multi-predicate conjunction).

use crate::accessibility::AccessibilityEngine;
use crate::capture::{CaptureFormat, ScreenCaptureEngine};
use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use crate::snapshot_store::SnapshotStore;
use gpui_telegram_proto::{
    AccessibilityNodeDto, PredicateEvalDto, StatePredicateDto, StatePredicateKind, VerifyOutcome,
    VerifyStateResultDto, WindowInfoDto,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Minimum number of predicates required by a `VerifyState` request.
pub const MIN_VERIFY_PREDICATES: usize = 1;
/// Maximum number of ANDed predicates allowed per `VerifyState` request.
pub const MAX_VERIFY_PREDICATES: usize = 8;
/// Maximum allowed polling timeout in milliseconds (30 seconds).
pub const MAX_VERIFY_TIMEOUT_MS: u64 = 30_000;
/// Minimum required consecutive stable samples.
pub const MIN_STABLE_SAMPLES: u8 = 1;
/// Maximum allowed consecutive stable samples.
pub const MAX_STABLE_SAMPLES: u8 = 5;

/// Input request for [`VerifyStateEngine::verify`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyStateRequest {
    pub session_id: Option<String>,
    pub pid: u32,
    pub window_id: u64,
    pub predicates: Vec<StatePredicateDto>,
    pub timeout_ms: Option<u64>,
    pub stable_samples: Option<u8>,
    pub include_screenshot: bool,
}

/// Abstract window & accessibility probe used by [`VerifyStateEngine`], allowing
/// production native inspection and deterministic unit testing of tri-state / flaky conditions.
pub trait VerifyStateProbe: Send + Sync {
    fn list_windows(&self, pid: u32) -> EngineResult<Vec<WindowInfoDto>>;
    fn capture_tree(
        &self,
        session_id: &str,
        pid: u32,
        window_id: u64,
        store: &SnapshotStore,
    ) -> EngineResult<Option<AccessibilityNodeDto>>;
}

/// Default probe backed by [`AccessibilityEngine`].
#[derive(Debug)]
pub struct NativeVerifyStateProbe {
    accessibility: Arc<AccessibilityEngine>,
}

impl NativeVerifyStateProbe {
    pub fn new(accessibility: Arc<AccessibilityEngine>) -> Self {
        Self { accessibility }
    }
}

impl VerifyStateProbe for NativeVerifyStateProbe {
    fn list_windows(&self, pid: u32) -> EngineResult<Vec<WindowInfoDto>> {
        self.accessibility.list_windows(Some(pid))
    }

    fn capture_tree(
        &self,
        session_id: &str,
        pid: u32,
        window_id: u64,
        store: &SnapshotStore,
    ) -> EngineResult<Option<AccessibilityNodeDto>> {
        // Use a dedicated internal probe session so verification polling never retires the caller's
        // live element tokens in `store`!
        let probe_store = SnapshotStore::new();
        let probe_sid = if session_id.trim().is_empty() {
            "__verify_probe__"
        } else {
            session_id
        };
        let _ = store;
        let snap = self.accessibility.capture_window_state(
            probe_sid,
            pid,
            Some(window_id),
            Some(8),
            &probe_store,
        )?;
        Ok(snap.tree)
    }
}

/// Applies strong Kleene tri-state negation: `Unknown` stays `Unknown`!
pub fn kleene_negate(outcome: VerifyOutcome, negate: bool) -> VerifyOutcome {
    if !negate {
        return outcome;
    }
    match outcome {
        VerifyOutcome::Satisfied => VerifyOutcome::Unsatisfied,
        VerifyOutcome::Unsatisfied => VerifyOutcome::Satisfied,
        VerifyOutcome::Unknown => VerifyOutcome::Unknown,
    }
}

/// Combines predicate outcomes under strong Kleene conjunction (AND).
/// `Unknown` NEVER collapses into `Satisfied`.
pub fn kleene_and(outcomes: &[VerifyOutcome]) -> VerifyOutcome {
    if outcomes.is_empty() {
        return VerifyOutcome::Unknown;
    }
    let mut saw_unknown = false;
    for outcome in outcomes {
        match outcome {
            VerifyOutcome::Unsatisfied => return VerifyOutcome::Unsatisfied,
            VerifyOutcome::Unknown => saw_unknown = true,
            VerifyOutcome::Satisfied => {}
        }
    }
    if saw_unknown {
        VerifyOutcome::Unknown
    } else {
        VerifyOutcome::Satisfied
    }
}

/// Validates predicate count (`1..=8`) and per-predicate required parameters.
pub fn validate_predicates(predicates: &[StatePredicateDto]) -> EngineResult<()> {
    if predicates.len() < MIN_VERIFY_PREDICATES || predicates.len() > MAX_VERIFY_PREDICATES {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "verify_state requires between {MIN_VERIFY_PREDICATES} and {MAX_VERIFY_PREDICATES} predicates, got {}",
            predicates.len()
        )));
    }
    for (idx, pred) in predicates.iter().enumerate() {
        match pred.kind {
            StatePredicateKind::WindowExists => {}
            StatePredicateKind::WindowBounds => {
                if pred.expected_bounds.is_none() {
                    return Err(RemoteEngineError::InvalidPredicate(format!(
                        "predicate[{idx}] (window_bounds) requires expected_bounds"
                    )));
                }
            }
            StatePredicateKind::ElementExists
            | StatePredicateKind::ElementEnabled
            | StatePredicateKind::ElementSelected => {
                if !has_element_selector(pred) {
                    return Err(RemoteEngineError::InvalidPredicate(format!(
                        "predicate[{idx}] ({:?}) requires at least one selector (element_token, role, or name_contains)",
                        pred.kind
                    )));
                }
            }
            StatePredicateKind::ElementValueEquals | StatePredicateKind::ElementValueContains => {
                if !has_element_selector(pred) {
                    return Err(RemoteEngineError::InvalidPredicate(format!(
                        "predicate[{idx}] ({:?}) requires at least one selector (element_token, role, or name_contains)",
                        pred.kind
                    )));
                }
                if pred.expected_value.is_none() {
                    return Err(RemoteEngineError::InvalidPredicate(format!(
                        "predicate[{idx}] ({:?}) requires expected_value",
                        pred.kind
                    )));
                }
            }
        }
    }
    Ok(())
}

fn has_element_selector(pred: &StatePredicateDto) -> bool {
    pred.element_token
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || pred.role.as_deref().is_some_and(|s| !s.trim().is_empty())
        || pred
            .name_contains
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
}

/// Evaluates `1..=8` ANDed semantic postconditions with bounded polling and stability confirmation.
pub struct VerifyStateEngine {
    probe: Arc<dyn VerifyStateProbe>,
    poll_interval: Duration,
}

impl VerifyStateEngine {
    pub fn new(accessibility: Arc<AccessibilityEngine>) -> Self {
        let poll_interval = if is_headless_test_env() {
            Duration::from_millis(5)
        } else {
            Duration::from_millis(50)
        };
        Self {
            probe: Arc::new(NativeVerifyStateProbe::new(accessibility)),
            poll_interval,
        }
    }

    pub fn with_probe(probe: Arc<dyn VerifyStateProbe>, poll_interval: Duration) -> Self {
        Self {
            probe,
            poll_interval: poll_interval.max(Duration::from_millis(1)),
        }
    }

    pub async fn verify(
        &self,
        req: &VerifyStateRequest,
        store: &SnapshotStore,
        capture: Option<&ScreenCaptureEngine>,
    ) -> EngineResult<VerifyStateResultDto> {
        validate_predicates(&req.predicates)?;

        let timeout_ms = req.timeout_ms.unwrap_or(0).min(MAX_VERIFY_TIMEOUT_MS);
        let required_stable = req
            .stable_samples
            .unwrap_or(MIN_STABLE_SAMPLES)
            .clamp(MIN_STABLE_SAMPLES, MAX_STABLE_SAMPLES);

        let started = Instant::now();
        let deadline = started + Duration::from_millis(timeout_ms);
        let mut consecutive_satisfied: u8 = 0;
        let mut last_evals: Vec<PredicateEvalDto>;
        let mut last_outcome: VerifyOutcome;

        loop {
            let (sample_outcome, evals) = self.evaluate_once(req, store);
            last_evals = evals;
            last_outcome = sample_outcome;

            if sample_outcome == VerifyOutcome::Satisfied {
                consecutive_satisfied = consecutive_satisfied.saturating_add(1);
                if consecutive_satisfied >= required_stable {
                    break;
                }
            } else {
                consecutive_satisfied = 0;
            }

            let now = Instant::now();
            if now >= deadline {
                // If the last sample happened to be Satisfied but we did not reach
                // `required_stable` consecutive samples before timeout, never report Satisfied!
                if last_outcome == VerifyOutcome::Satisfied
                    && consecutive_satisfied < required_stable
                {
                    last_outcome = VerifyOutcome::Unsatisfied;
                }
                break;
            }

            let remaining = deadline.saturating_duration_since(now);
            tokio::time::sleep(self.poll_interval.min(remaining)).await;
        }

        let frame_data_url = if req.include_screenshot {
            capture.and_then(|cap| {
                let win_info = self
                    .probe
                    .list_windows(req.pid)
                    .ok()
                    .and_then(|wins| wins.into_iter().find(|w| w.window_id == req.window_id));
                let display_id = win_info.as_ref().and_then(|w| w.display_id).unwrap_or(0);
                let fallback_bounds = win_info.as_ref().map(|w| w.bounds);
                cap.capture_window_by_id(
                    req.window_id,
                    display_id,
                    fallback_bounds,
                    Some(1280),
                    CaptureFormat::Jpeg { quality: 75 },
                )
                .ok()
                .map(|f| f.to_data_url())
            })
        } else {
            None
        };

        Ok(VerifyStateResultDto {
            outcome: last_outcome,
            stable_samples_observed: consecutive_satisfied,
            elapsed_ms: started.elapsed().as_millis() as u64,
            predicates: last_evals,
            frame_data_url,
        })
    }

    fn evaluate_once(
        &self,
        req: &VerifyStateRequest,
        store: &SnapshotStore,
    ) -> (VerifyOutcome, Vec<PredicateEvalDto>) {
        let windows_res = self.probe.list_windows(req.pid);
        let target_window: Result<Option<WindowInfoDto>, String> = match windows_res {
            Ok(list) => Ok(list.into_iter().find(|w| w.window_id == req.window_id)),
            Err(err) => Err(err.to_string()),
        };

        let needs_tree = req.predicates.iter().any(|p| {
            !matches!(
                p.kind,
                StatePredicateKind::WindowExists | StatePredicateKind::WindowBounds
            )
        });

        let session_id = req.session_id.as_deref().unwrap_or("");
        let tree_res: Option<Result<Option<AccessibilityNodeDto>, String>> = if needs_tree {
            match &target_window {
                Ok(Some(_)) => Some(
                    self.probe
                        .capture_tree(session_id, req.pid, req.window_id, store)
                        .map_err(|e| e.to_string()),
                ),
                Ok(None) => Some(Ok(None)),
                Err(err) => Some(Err(err.clone())),
            }
        } else {
            None
        };

        let mut evals = Vec::with_capacity(req.predicates.len());
        let mut outcomes = Vec::with_capacity(req.predicates.len());

        for (index, pred) in req.predicates.iter().enumerate() {
            let (outcome, reason) = evaluate_single_predicate(
                pred,
                session_id,
                &target_window,
                tree_res.as_ref(),
                store,
            );
            outcomes.push(outcome);
            evals.push(PredicateEvalDto {
                index,
                kind: pred.kind,
                outcome,
                reason,
            });
        }

        (kleene_and(&outcomes), evals)
    }
}

fn evaluate_single_predicate(
    pred: &StatePredicateDto,
    session_id: &str,
    target_window: &Result<Option<WindowInfoDto>, String>,
    tree_res: Option<&Result<Option<AccessibilityNodeDto>, String>>,
    store: &SnapshotStore,
) -> (VerifyOutcome, Option<String>) {
    match pred.kind {
        StatePredicateKind::WindowExists => match target_window {
            Err(err) => (
                VerifyOutcome::Unknown,
                Some(format!("cannot observe window existence: {err}")),
            ),
            Ok(Some(_)) => (kleene_negate(VerifyOutcome::Satisfied, pred.negate), None),
            Ok(None) => (
                kleene_negate(VerifyOutcome::Unsatisfied, pred.negate),
                Some("target window does not exist".to_string()),
            ),
        },
        StatePredicateKind::WindowBounds => {
            let Some(expected) = pred.expected_bounds else {
                return (
                    VerifyOutcome::Unknown,
                    Some("missing expected_bounds".to_string()),
                );
            };
            match target_window {
                Err(err) => (
                    VerifyOutcome::Unknown,
                    Some(format!("cannot observe window bounds: {err}")),
                ),
                Ok(None) => (
                    if pred.negate {
                        VerifyOutcome::Unknown
                    } else {
                        VerifyOutcome::Unsatisfied
                    },
                    Some("target window not found while checking bounds".to_string()),
                ),
                Ok(Some(win)) => {
                    let raw = if win.bounds == expected {
                        VerifyOutcome::Satisfied
                    } else {
                        VerifyOutcome::Unsatisfied
                    };
                    let outcome = kleene_negate(raw, pred.negate);
                    let reason = if outcome == VerifyOutcome::Satisfied {
                        None
                    } else {
                        Some(format!(
                            "window bounds {:?} vs expected {:?}",
                            win.bounds, expected
                        ))
                    };
                    (outcome, reason)
                }
            }
        }
        StatePredicateKind::ElementExists
        | StatePredicateKind::ElementValueEquals
        | StatePredicateKind::ElementValueContains
        | StatePredicateKind::ElementEnabled
        | StatePredicateKind::ElementSelected => {
            let Some(tree_state) = tree_res else {
                return (
                    VerifyOutcome::Unknown,
                    Some("accessibility tree probe was not executed".to_string()),
                );
            };
            let tree = match tree_state {
                Err(err) => {
                    return (
                        VerifyOutcome::Unknown,
                        Some(format!("accessibility observation unavailable: {err}")),
                    );
                }
                Ok(None) => {
                    if pred.kind == StatePredicateKind::ElementExists {
                        return (
                            kleene_negate(VerifyOutcome::Unsatisfied, pred.negate),
                            Some("target window absent".to_string()),
                        );
                    }
                    return (
                        if pred.negate {
                            VerifyOutcome::Unknown
                        } else {
                            VerifyOutcome::Unsatisfied
                        },
                        Some("target window absent; element property cannot be observed".to_string()),
                    );
                }
                Ok(Some(root)) => root,
            };

            // If element_token is provided, resolve its stable element_id from caller's snapshot store.
            let token_target_element_id: Option<String> =
                if let Some(tok) = pred.element_token.as_deref().filter(|s| !s.trim().is_empty()) {
                    if session_id.trim().is_empty() {
                        return (
                            VerifyOutcome::Unknown,
                            Some("session_id is required to resolve element_token in verify_state".to_string()),
                        );
                    }
                    match store.resolve_token(session_id, tok) {
                        Ok(record) => Some(record.element_id),
                        Err(err) => {
                            return (
                                VerifyOutcome::Unknown,
                                Some(format!("failed to resolve element_token '{tok}': {err}")),
                            );
                        }
                    }
                } else {
                    None
                };

            let matched = find_matching_node(
                tree,
                token_target_element_id.as_deref(),
                pred.role.as_deref(),
                pred.name_contains.as_deref(),
            );

            evaluate_element_predicate(pred, matched)
        }
    }
}

fn find_matching_node<'a>(
    node: &'a AccessibilityNodeDto,
    target_element_id: Option<&str>,
    role: Option<&str>,
    name_contains: Option<&str>,
) -> Option<&'a AccessibilityNodeDto> {
    let element_id_ok = target_element_id.is_none_or(|id| node.element_id == id);
    let role_ok = role
        .filter(|r| !r.trim().is_empty())
        .is_none_or(|r| node.role.eq_ignore_ascii_case(r.trim()));
    let name_ok = name_contains
        .filter(|n| !n.trim().is_empty())
        .is_none_or(|needle| {
            let needle_low = needle.to_ascii_lowercase();
            node.name
                .as_deref()
                .is_some_and(|name| name.to_ascii_lowercase().contains(&needle_low))
        });

    if element_id_ok && role_ok && name_ok {
        return Some(node);
    }
    for child in &node.children {
        if let Some(found) = find_matching_node(child, target_element_id, role, name_contains) {
            return Some(found);
        }
    }
    None
}

fn evaluate_element_predicate(
    pred: &StatePredicateDto,
    matched: Option<&AccessibilityNodeDto>,
) -> (VerifyOutcome, Option<String>) {
    match pred.kind {
        StatePredicateKind::ElementExists => {
            let raw = if matched.is_some() {
                VerifyOutcome::Satisfied
            } else {
                VerifyOutcome::Unsatisfied
            };
            let outcome = kleene_negate(raw, pred.negate);
            let reason = if outcome == VerifyOutcome::Satisfied {
                None
            } else if matched.is_some() {
                Some("matching element still exists".to_string())
            } else {
                Some("no matching accessibility element found".to_string())
            };
            (outcome, reason)
        }
        StatePredicateKind::ElementValueEquals => {
            let Some(expected) = pred.expected_value.as_deref() else {
                return (
                    VerifyOutcome::Unknown,
                    Some("missing expected_value".to_string()),
                );
            };
            let Some(node) = matched else {
                return (
                    if pred.negate {
                        VerifyOutcome::Unknown
                    } else {
                        VerifyOutcome::Unsatisfied
                    },
                    Some("matching element not found".to_string()),
                );
            };
            let Some(actual) = node.value.as_deref() else {
                return (
                    if pred.negate {
                        VerifyOutcome::Unknown
                    } else {
                        VerifyOutcome::Unsatisfied
                    },
                    Some("element exposes no AXValue attribute".to_string()),
                );
            };
            let raw = if actual == expected {
                VerifyOutcome::Satisfied
            } else {
                VerifyOutcome::Unsatisfied
            };
            let outcome = kleene_negate(raw, pred.negate);
            let reason = if outcome == VerifyOutcome::Satisfied {
                None
            } else {
                Some(format!("element value '{actual}' != '{expected}'"))
            };
            (outcome, reason)
        }
        StatePredicateKind::ElementValueContains => {
            let Some(expected) = pred.expected_value.as_deref() else {
                return (
                    VerifyOutcome::Unknown,
                    Some("missing expected_value".to_string()),
                );
            };
            let Some(node) = matched else {
                return (
                    if pred.negate {
                        VerifyOutcome::Unknown
                    } else {
                        VerifyOutcome::Unsatisfied
                    },
                    Some("matching element not found".to_string()),
                );
            };
            let Some(actual) = node.value.as_deref() else {
                return (
                    if pred.negate {
                        VerifyOutcome::Unknown
                    } else {
                        VerifyOutcome::Unsatisfied
                    },
                    Some("element exposes no AXValue attribute".to_string()),
                );
            };
            let raw = if actual.contains(expected) {
                VerifyOutcome::Satisfied
            } else {
                VerifyOutcome::Unsatisfied
            };
            let outcome = kleene_negate(raw, pred.negate);
            let reason = if outcome == VerifyOutcome::Satisfied {
                None
            } else {
                Some(format!("element value '{actual}' does not contain '{expected}'"))
            };
            (outcome, reason)
        }
        StatePredicateKind::ElementEnabled => {
            let expected = pred.expected_bool.unwrap_or(true);
            let Some(node) = matched else {
                return (
                    if pred.negate {
                        VerifyOutcome::Unknown
                    } else {
                        VerifyOutcome::Unsatisfied
                    },
                    Some("matching element not found".to_string()),
                );
            };
            let Some(actual) = node.enabled else {
                return (
                    VerifyOutcome::Unknown,
                    Some("element enabled state is unavailable on this host".to_string()),
                );
            };
            let raw = if actual == expected {
                VerifyOutcome::Satisfied
            } else {
                VerifyOutcome::Unsatisfied
            };
            let outcome = kleene_negate(raw, pred.negate);
            let reason = if outcome == VerifyOutcome::Satisfied {
                None
            } else {
                Some(format!("element enabled={actual} vs expected {expected}"))
            };
            (outcome, reason)
        }
        StatePredicateKind::ElementSelected => {
            let expected = pred.expected_bool.unwrap_or(true);
            let Some(node) = matched else {
                return (
                    if pred.negate {
                        VerifyOutcome::Unknown
                    } else {
                        VerifyOutcome::Unsatisfied
                    },
                    Some("matching element not found".to_string()),
                );
            };
            let Some(actual) = node.selected else {
                return (
                    VerifyOutcome::Unknown,
                    Some("element selected state is unavailable on this host".to_string()),
                );
            };
            let raw = if actual == expected {
                VerifyOutcome::Satisfied
            } else {
                VerifyOutcome::Unsatisfied
            };
            let outcome = kleene_negate(raw, pred.negate);
            let reason = if outcome == VerifyOutcome::Satisfied {
                None
            } else {
                Some(format!("element selected={actual} vs expected {expected}"))
            };
            (outcome, reason)
        }
        StatePredicateKind::WindowExists | StatePredicateKind::WindowBounds => {
            (VerifyOutcome::Unknown, Some("unexpected window predicate".to_string()))
        }
    }
}
