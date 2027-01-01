//! OpenClaw LLM Transport, Rate Limiting Gate, and Retry Diagnostics
//!
//! Mirrors:
//! - `src/llm/ai-transport-host.ts`
//! - `src/llm/provider-rate-limit.ts`
//! - `src/llm/provider-rate-limit-stream.ts`
//! - `src/llm/stream.ts`
//! - `src/llm/utils/retry.ts`
//! - `src/llm/model-runtime-binding.ts`
//! - `src/llm/model-transport-context.ts`

use std::collections::{HashMap, VecDeque};
use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequestPriority {
    Interactive,
    Background,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitWaiter {
    pub order: u64,
    pub priority: RequestPriority,
    pub requested_at_ms: u64,
    pub max_retry_delay_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitGate {
    pub route_key: String,
    pub retry_at_ms: u64,
    pub next_at_ms: u64,
    pub queue: VecDeque<RateLimitWaiter>,
}

impl RateLimitGate {
    pub fn new(route_key: impl Into<String>) -> Self {
        Self {
            route_key: route_key.into(),
            retry_at_ms: 0,
            next_at_ms: 0,
            queue: VecDeque::new(),
        }
    }

    pub fn is_open(&self, now_ms: u64) -> bool {
        now_ms >= self.retry_at_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionResult {
    AdmittedImmediate,
    AdmittedFromQueue { wait_ms: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionError {
    RateLimited { retry_at_ms: u64, queue_depth: usize },
    TimeoutExceeded { wait_ms: u64, max_retry_delay_ms: u64 },
}

#[derive(Debug, Default)]
pub struct RateLimitAdmissionController {
    gates: HashMap<String, RateLimitGate>,
    waiter_order_counter: u64,
}

impl RateLimitAdmissionController {
    pub fn new() -> Self {
        Self {
            gates: HashMap::new(),
            waiter_order_counter: 0,
        }
    }


    pub fn record_success(&mut self, route: &str) {
        if let Some(gate) = self.gates.get_mut(route) {
            gate.retry_at_ms = 0;
            gate.next_at_ms = 0;
        }
    }


}

pub const REPEATED_TOOL_ERROR_CODE: &str = "repeated_tool";
pub const REPETITIVE_OUTPUT_ERROR_CODE: &str = "repetitive_output";
pub const PROVIDER_FAILURE_WITH_OUTPUT_ERROR_CODE: &str = "provider_failure_with_output";
pub const PROVIDER_POST_DISPATCH_AMBIGUITY_ERROR_CODE: &str = "provider_post_dispatch_ambiguity";
pub const WEBSOCKET_NON_RETRYABLE_CLOSE_ERROR_CODE: &str = "websocket_non_retryable_close";


