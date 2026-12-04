//! Accurate turn tokens-per-second calculation (`TurnTpsCalculator`).
//!
//! Computes weighted tokens/sec strictly across `[first_token_ms, streamed_ms]`
//! for each step, excluding time-to-first-token (TTFT) and inter-step tool
//! execution wait time.

use serde::{Deserialize, Serialize};

/// Per-step streaming timing and output token count within a turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTiming {
    pub output_tokens: u64,
    pub first_token_ms: Option<u64>,
    pub streamed_ms: Option<u64>,
    pub finished: bool,
}

/// Stateless calculator for weighted multi-step turn throughput (tokens / sec).
#[derive(Debug, Clone, Copy, Default)]
pub struct TurnTpsCalculator;

impl TurnTpsCalculator {
    /// Computes weighted output tokens per second across all steps in a turn.
    ///
    /// Returns `None` if `steps` is empty, if *any* step is still unfinished,
    /// or if total active streaming duration (`sum(streamed_ms - first_token_ms)`)
    /// is `0`.
    pub fn compute(steps: &[StepTiming]) -> Option<f64> {
        if steps.is_empty() {
            return None;
        }

        let mut total_tokens: u64 = 0;
        let mut total_streamed_ms: u64 = 0;

        for step in steps {
            if !step.finished {
                return None;
            }
            if let (Some(first), Some(end)) = (step.first_token_ms, step.streamed_ms) {
                if end > first {
                    total_streamed_ms = total_streamed_ms.saturating_add(end - first);
                    total_tokens = total_tokens.saturating_add(step.output_tokens);
                }
            }
        }

        if total_streamed_ms == 0 {
            return None;
        }

        Some((total_tokens as f64) * 1000.0 / (total_streamed_ms as f64))
    }
}
