//! Per-trajectory CUA resource budget guard (`max_steps`, `max_image_tokens`, `max_usd_budget`).

use std::collections::{HashMap, VecDeque};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::recovery_hint::clamp_recovery_hint;

/// Environment variable overriding [`CuaBudgetConfig::max_steps`].
pub const ENV_CUA_MAX_STEPS: &str = "FABUSHI_CUA_MAX_STEPS";
/// Environment variable overriding [`CuaBudgetConfig::max_image_tokens`].
pub const ENV_CUA_MAX_IMAGE_TOKENS: &str = "FABUSHI_CUA_MAX_IMAGE_TOKENS";
/// Environment variable overriding [`CuaBudgetConfig::max_usd_budget`].
pub const ENV_CUA_MAX_USD_BUDGET: &str = "FABUSHI_CUA_MAX_USD_BUDGET";

const MAX_TRACKED_BUDGET_SESSIONS: usize = 256;

/// Hard per-trajectory resource limits for CUA agent loops (`max_steps`, `max_image_tokens`, `max_usd_budget`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CuaBudgetConfig {
    pub max_steps: u32,
    pub max_image_tokens: u64,
    pub max_usd_budget: f64,
}

impl Default for CuaBudgetConfig {
    fn default() -> Self {
        Self {
            max_steps: 60,
            max_image_tokens: 150_000,
            max_usd_budget: 2.0,
        }
    }
}

impl CuaBudgetConfig {
    /// Loads budget limits from `FABUSHI_CUA_MAX_*` environment variables with safe clamping.
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(raw) = std::env::var(ENV_CUA_MAX_STEPS) {
            if let Ok(v) = raw.trim().parse::<u32>() {
                cfg.max_steps = v.clamp(1, 500);
            }
        }
        if let Ok(raw) = std::env::var(ENV_CUA_MAX_IMAGE_TOKENS) {
            if let Ok(v) = raw.trim().parse::<u64>() {
                cfg.max_image_tokens = v.clamp(1_000, 2_000_000);
            }
        }
        if let Ok(raw) = std::env::var(ENV_CUA_MAX_USD_BUDGET) {
            if let Ok(v) = raw.trim().parse::<f64>() {
                if v.is_finite() && v > 0.0 {
                    cfg.max_usd_budget = v.clamp(0.01, 100.0);
                }
            }
        }
        cfg
    }
}

/// Current usage snapshot returned by [`CuaTrajectoryBudgetGuard`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CuaBudgetSnapshot {
    pub steps_used: u32,
    pub image_tokens_used: u64,
    pub usd_spent: f64,
    pub remaining_steps: u32,
    pub remaining_image_tokens: u64,
    pub remaining_usd: f64,
}

/// Hard stop error returned when a CUA trajectory exceeds its step, image-token, or USD cap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CuaBudgetExceeded {
    pub dimension: String,
    pub limit_display: String,
    pub used_display: String,
    pub hint: String,
}

/// Enforces hard step, image-token, and USD spend caps on CUA trajectories.
#[derive(Debug, Clone)]
pub struct CuaTrajectoryBudgetGuard {
    config: CuaBudgetConfig,
    steps_used: u32,
    image_tokens_used: u64,
    usd_spent: f64,
}

impl Default for CuaTrajectoryBudgetGuard {
    fn default() -> Self {
        Self::new(CuaBudgetConfig::default())
    }
}

impl CuaTrajectoryBudgetGuard {
    pub fn new(config: CuaBudgetConfig) -> Self {
        Self {
            config,
            steps_used: 0,
            image_tokens_used: 0,
            usd_spent: 0.0,
        }
    }

    pub fn from_env() -> Self {
        Self::new(CuaBudgetConfig::from_env())
    }

    pub fn config(&self) -> CuaBudgetConfig {
        self.config
    }

    /// Estimates VLM image tokens for a screenshot of `width x height` pixels (standard 28x28 tile heuristic, bounded).
    pub fn estimate_image_tokens(width: u32, height: u32) -> u64 {
        if width == 0 || height == 0 {
            return 256;
        }
        let tiles_x = (width as u64).div_ceil(28).max(1);
        let tiles_y = (height as u64).div_ceil(28).max(1);
        (tiles_x.saturating_mul(tiles_y)).clamp(85, 16_384)
    }

    pub fn snapshot(&self) -> CuaBudgetSnapshot {
        CuaBudgetSnapshot {
            steps_used: self.steps_used,
            image_tokens_used: self.image_tokens_used,
            usd_spent: self.usd_spent,
            remaining_steps: self.config.max_steps.saturating_sub(self.steps_used),
            remaining_image_tokens: self
                .config
                .max_image_tokens
                .saturating_sub(self.image_tokens_used),
            remaining_usd: (self.config.max_usd_budget - self.usd_spent).max(0.0),
        }
    }

    /// Checks whether adding `(steps_delta, image_tokens_delta, usd_delta)` fits inside budget;
    /// commits the delta on success or fails closed with [`CuaBudgetExceeded`].
    pub fn check_and_record(
        &mut self,
        steps_delta: u32,
        image_tokens_delta: u64,
        usd_delta: f64,
    ) -> Result<CuaBudgetSnapshot, CuaBudgetExceeded> {
        let next_steps = self.steps_used.saturating_add(steps_delta);
        if next_steps > self.config.max_steps {
            return Err(CuaBudgetExceeded {
                dimension: "max_steps".to_string(),
                limit_display: self.config.max_steps.to_string(),
                used_display: next_steps.to_string(),
                hint: clamp_recovery_hint(
                    "CUA trajectory step budget reached. Batch actions with computer_run_steps or summarize current progress to the user.",
                ),
            });
        }
        let next_img = self.image_tokens_used.saturating_add(image_tokens_delta);
        if next_img > self.config.max_image_tokens {
            return Err(CuaBudgetExceeded {
                dimension: "max_image_tokens".to_string(),
                limit_display: self.config.max_image_tokens.to_string(),
                used_display: next_img.to_string(),
                hint: clamp_recovery_hint(
                    "CUA image token budget reached. Use capture_mode=\"ax\" with since=\"latest\" and query filters or summarize progress.",
                ),
            });
        }
        let safe_usd_delta = if usd_delta.is_finite() && usd_delta > 0.0 {
            usd_delta
        } else {
            0.0
        };
        let next_usd = self.usd_spent + safe_usd_delta;
        if next_usd > self.config.max_usd_budget + 1e-9 {
            return Err(CuaBudgetExceeded {
                dimension: "max_usd_budget".to_string(),
                limit_display: format!("${:.2}", self.config.max_usd_budget),
                used_display: format!("${:.4}", next_usd),
                hint: clamp_recovery_hint(
                    "CUA trajectory USD budget cap reached. Stop executing extra actions and report verified status to the user.",
                ),
            });
        }
        self.steps_used = next_steps;
        self.image_tokens_used = next_img;
        self.usd_spent = next_usd;
        Ok(self.snapshot())
    }
}

/// Thread-safe bounded per-session registry enforcing [`CuaTrajectoryBudgetGuard`] across live CUA tool calls.
#[derive(Debug)]
pub struct CuaSessionBudgetRegistry {
    default_config: CuaBudgetConfig,
    state: Mutex<SessionBudgetState>,
}

#[derive(Debug, Default)]
struct SessionBudgetState {
    order: VecDeque<String>,
    guards: HashMap<String, CuaTrajectoryBudgetGuard>,
}

impl Default for CuaSessionBudgetRegistry {
    fn default() -> Self {
        Self::new(CuaBudgetConfig::from_env())
    }
}

impl CuaSessionBudgetRegistry {
    pub fn new(default_config: CuaBudgetConfig) -> Self {
        Self {
            default_config,
            state: Mutex::new(SessionBudgetState::default()),
        }
    }

    pub fn set_session_config(&self, session_id: &str, config: CuaBudgetConfig) {
        let key = normalize_budget_session_key(session_id);
        let mut st = self.state.lock();
        if !st.guards.contains_key(&key) {
            evict_if_full(&mut st);
            st.order.push_back(key.clone());
        }
        st.guards.insert(key, CuaTrajectoryBudgetGuard::new(config));
    }

    pub fn check_and_record(
        &self,
        session_id: &str,
        steps_delta: u32,
        image_tokens_delta: u64,
        usd_delta: f64,
    ) -> Result<CuaBudgetSnapshot, CuaBudgetExceeded> {
        let key = normalize_budget_session_key(session_id);
        let mut st = self.state.lock();
        if !st.guards.contains_key(&key) {
            evict_if_full(&mut st);
            st.order.push_back(key.clone());
            st.guards
                .insert(key.clone(), CuaTrajectoryBudgetGuard::new(self.default_config));
        }
        st.guards
            .get_mut(&key)
            .expect("inserted budget guard")
            .check_and_record(steps_delta, image_tokens_delta, usd_delta)
    }

    pub fn reset(&self, session_id: &str) {
        let key = normalize_budget_session_key(session_id);
        self.state.lock().guards.remove(&key);
    }

    pub fn snapshot(&self, session_id: &str) -> CuaBudgetSnapshot {
        let key = normalize_budget_session_key(session_id);
        self.state
            .lock()
            .guards
            .get(&key)
            .map(CuaTrajectoryBudgetGuard::snapshot)
            .unwrap_or_else(|| CuaTrajectoryBudgetGuard::new(self.default_config).snapshot())
    }
}

fn normalize_budget_session_key(session_id: &str) -> String {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

fn evict_if_full(st: &mut SessionBudgetState) {
    while st.order.len() >= MAX_TRACKED_BUDGET_SESSIONS {
        if let Some(oldest) = st.order.pop_front() {
            st.guards.remove(&oldest);
        } else {
            break;
        }
    }
}
