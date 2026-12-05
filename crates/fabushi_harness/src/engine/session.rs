//! Per-session runtime state (`SessionTurnContext`) integrating `opencode_core` primitives
//! with hydrated progressive tools.

use std::collections::HashSet;

use crate::runtime_core::{
    Attempt, Delivery, HarnessTurnFence, LineReveal, LineRevealConfig, QueueEffect, QueueEvent,
    QueueMachine, QueuedPrompt, StepTiming, TurnTpsCalculator,
};

/// Per-session runtime state integrating `opencode_core` primitives and hydrated progressive tools.
pub struct SessionTurnContext {
    pub fence: HarnessTurnFence,
    pub queue: QueueMachine,
    pub reveal: LineReveal,
    pub step_timings: Vec<StepTiming>,
    pub active_scenes: HashSet<String>,
    pub hydrated_tools: HashSet<String>,
}

impl SessionTurnContext {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            fence: HarnessTurnFence::new(session_id),
            queue: QueueMachine::new(),
            reveal: LineReveal::new(LineRevealConfig::default()),
            step_timings: Vec::new(),
            active_scenes: HashSet::new(),
            hydrated_tools: HashSet::new(),
        }
    }

    /// Enqueues a user prompt into `opencode_core::QueueMachine` and returns emitted effects.
    pub fn enqueue_prompt(
        &mut self,
        prompt_id: impl Into<String>,
        text: impl Into<String>,
        delivery: Delivery,
        now_ms: u64,
    ) -> Vec<QueueEffect> {
        let prompt = QueuedPrompt {
            id: prompt_id.into(),
            text: text.into(),
            delivery,
            agent: None,
            model: None,
            enqueued_at_ms: now_ms,
        };
        self.queue.step(QueueEvent::Enqueue { prompt, now_ms })
    }

    /// Marks the latest queue mutation attempt as succeeded.
    pub fn confirm_queue_mutation(&mut self, attempt: Attempt) -> Vec<QueueEffect> {
        self.queue.step(QueueEvent::MutationSucceeded { attempt })
    }

    /// Feeds a streamed assistant text delta into `LineReveal` and returns the safe visible slice.
    pub fn push_stream_delta(&mut self, delta: &str, dt_ms: f32) -> &str {
        self.reveal.push_delta(delta, Some(dt_ms));
        self.reveal.tick(dt_ms)
    }

    /// Computes accurate weighted tokens/sec across completed steps via `TurnTpsCalculator`.
    pub fn compute_turn_tps(&self) -> Option<f64> {
        TurnTpsCalculator::compute(&self.step_timings)
    }
}
