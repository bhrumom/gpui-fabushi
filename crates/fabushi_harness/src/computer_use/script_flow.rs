//! Bounded structured CUA flow runner (`CuaScriptFlowRunner`) for loops and effect-based
//! branches executed in one model turn without spawning external interpreters.

use serde::{Deserialize, Serialize};

use super::batch::{CuaBatchStep, CuaBatchStepOutcome, CuaBatchValidationError};
use super::policy::{CuaToolActionClass, classify_computer_tool};
use super::recovery_hint::CuaActionEffect;

/// Maximum total steps expanded/executed by [`CuaScriptFlowRunner`] in one turn.
pub const MAX_SCRIPT_FLOW_STEPS: usize = 100;
/// Maximum nesting depth permitted in [`CuaScriptFlowRunner`].
pub const MAX_SCRIPT_FLOW_DEPTH: usize = 4;

/// Bounded structured flow operation supported by [`CuaScriptFlowRunner`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CuaFlowOp {
    Step {
        step: CuaBatchStep,
    },
    Repeat {
        count: usize,
        ops: Vec<CuaFlowOp>,
    },
    IfLastEffect {
        equals: CuaActionEffect,
        then_ops: Vec<CuaFlowOp>,
        #[serde(default)]
        else_ops: Vec<CuaFlowOp>,
    },
}

/// Deterministic, shell-free bounded flow runner expanding/executing structured GUI loops and
/// effect-based branches in one turn without spawning external interpreters or unbounded loops.
#[derive(Debug, Clone)]
pub struct CuaScriptFlowRunner {
    max_steps: usize,
    max_depth: usize,
}

impl Default for CuaScriptFlowRunner {
    fn default() -> Self {
        Self::new(MAX_SCRIPT_FLOW_STEPS, MAX_SCRIPT_FLOW_DEPTH)
    }
}

impl CuaScriptFlowRunner {
    pub fn new(max_steps: usize, max_depth: usize) -> Self {
        Self {
            max_steps: max_steps.clamp(1, MAX_SCRIPT_FLOW_STEPS),
            max_depth: max_depth.clamp(1, MAX_SCRIPT_FLOW_DEPTH),
        }
    }

    /// Validates a flow program against hard nesting depth, total expanded step caps, and
    /// browser-shadow prohibitions before execution begins.
    pub fn validate_ops(&self, ops: &[CuaFlowOp]) -> Result<usize, CuaBatchValidationError> {
        let mut worst_case_steps = 0usize;
        self.validate_ops_rec(ops, 0, &mut worst_case_steps)?;
        if worst_case_steps == 0 {
            return Err(CuaBatchValidationError::EmptySteps);
        }
        Ok(worst_case_steps)
    }

    fn validate_ops_rec(
        &self,
        ops: &[CuaFlowOp],
        depth: usize,
        total: &mut usize,
    ) -> Result<(), CuaBatchValidationError> {
        if depth > self.max_depth {
            return Err(CuaBatchValidationError::InvalidStep {
                index: *total,
                action: "flow".to_string(),
                reason: format!("flow nesting exceeds max depth {}", self.max_depth),
            });
        }
        for op in ops {
            match op {
                CuaFlowOp::Step { step } => {
                    let act = step.action.trim();
                    if act.is_empty() {
                        return Err(CuaBatchValidationError::EmptyAction { index: *total });
                    }
                    if classify_computer_tool(act) == CuaToolActionClass::BlockedBrowserShadow {
                        return Err(CuaBatchValidationError::BlockedBrowserShadow {
                            index: *total,
                            action: act.to_string(),
                        });
                    }
                    *total = total.saturating_add(1);
                    if *total > self.max_steps {
                        return Err(CuaBatchValidationError::TooManySteps {
                            got: *total,
                            max: self.max_steps,
                        });
                    }
                }
                CuaFlowOp::Repeat { count, ops: inner } => {
                    if *count == 0 || *count > self.max_steps {
                        return Err(CuaBatchValidationError::InvalidStep {
                            index: *total,
                            action: "repeat".to_string(),
                            reason: format!("repeat count must be in 1..={}", self.max_steps),
                        });
                    }
                    for _ in 0..*count {
                        self.validate_ops_rec(inner, depth + 1, total)?;
                    }
                }
                CuaFlowOp::IfLastEffect {
                    then_ops, else_ops, ..
                } => {
                    let mut then_total = *total;
                    let mut else_total = *total;
                    self.validate_ops_rec(then_ops, depth + 1, &mut then_total)?;
                    self.validate_ops_rec(else_ops, depth + 1, &mut else_total)?;
                    *total = then_total.max(else_total);
                }
            }
        }
        Ok(())
    }

    /// Executes a validated flow using caller-provided step callback `exec`, propagating the latest
    /// [`CuaActionEffect`] to `IfLastEffect` branches and stopping immediately on hard errors.
    pub fn run_sync<F>(
        &self,
        ops: &[CuaFlowOp],
        mut exec: F,
    ) -> Result<Vec<CuaBatchStepOutcome>, CuaBatchValidationError>
    where
        F: FnMut(usize, &CuaBatchStep) -> CuaBatchStepOutcome,
    {
        self.validate_ops(ops)?;
        let mut outcomes = Vec::new();
        let mut last_effect = CuaActionEffect::Confirmed;
        let mut halted = false;
        self.run_ops_rec(ops, 0, &mut exec, &mut outcomes, &mut last_effect, &mut halted);
        Ok(outcomes)
    }

    fn run_ops_rec<F>(
        &self,
        ops: &[CuaFlowOp],
        depth: usize,
        exec: &mut F,
        outcomes: &mut Vec<CuaBatchStepOutcome>,
        last_effect: &mut CuaActionEffect,
        halted: &mut bool,
    ) where
        F: FnMut(usize, &CuaBatchStep) -> CuaBatchStepOutcome,
    {
        if *halted || depth > self.max_depth {
            return;
        }
        for op in ops {
            if *halted || outcomes.len() >= self.max_steps {
                return;
            }
            match op {
                CuaFlowOp::Step { step } => {
                    let idx = outcomes.len();
                    let outcome = exec(idx, step);
                    *last_effect = outcome.effect;
                    let ok = outcome.ok;
                    outcomes.push(outcome);
                    if !ok {
                        *halted = true;
                        return;
                    }
                }
                CuaFlowOp::Repeat { count, ops: inner } => {
                    for _ in 0..*count {
                        self.run_ops_rec(inner, depth + 1, exec, outcomes, last_effect, halted);
                        if *halted {
                            return;
                        }
                    }
                }
                CuaFlowOp::IfLastEffect {
                    equals,
                    then_ops,
                    else_ops,
                } => {
                    let branch = if *last_effect == *equals {
                        then_ops
                    } else {
                        else_ops
                    };
                    self.run_ops_rec(branch, depth + 1, exec, outcomes, last_effect, halted);
                }
            }
        }
    }
}
