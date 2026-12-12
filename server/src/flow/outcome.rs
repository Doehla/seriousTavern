//! Outcomes, lifecycle states, and the named flow error (§9.1).

use std::fmt;

use super::effect::ModelCallEffect;

// --- outcomes, lifecycle, errors ----------------------------------------------

/// Pass lifecycle states (§9.1); exhaustive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    /// Stage(s) executing (transient, inside the runner).
    Running,
    /// A stage requested approval; [`Outcome::lifecycle`] maps Paused here.
    PausedForApproval,
    /// Failed at a named step with a restore checkpoint.
    Failed,
    /// Transient: visible only inside `recover()`; never returned by
    /// run/resume.
    Recovering,
    /// Pass completed.
    Done,
}

/// Restore checkpoint: the context the step at `at_step` received (§9.2).
#[derive(Debug, Clone, PartialEq)]
pub struct Checkpoint<C> {
    /// Caller-supplied pass id, carried through recovery (§3).
    pub pass_id: String,
    /// 0-based step index this checkpoint guards.
    pub at_step: usize,
    /// Context value at the stage boundary.
    pub context: C,
}

/// Failure detail: named step + error + checkpoint (§9.1 "failure at a named
/// step with a restore checkpoint").
#[derive(Debug, Clone, PartialEq)]
pub struct Failure<C> {
    /// Stable name of the failing stage.
    pub step: &'static str,
    /// 0-based step index of the failing stage.
    pub step_seq: usize,
    /// Stage vs effect failure + deterministic message.
    pub error: FlowError,
    /// The context the failed step received.
    pub checkpoint: Checkpoint<C>,
}

/// Inspectable pass outcome (§9.1).
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome<C> {
    /// Pass completed; model calls collected as values, keyed by step_seq.
    Success {
        /// Pass id the pass ran under.
        pass_id: String,
        /// Final context.
        context: C,
        /// `(step_seq, call)` for every ModelCall effect, in stage order.
        model_calls: Vec<(usize, ModelCallEffect)>,
    },
    /// Paused at a stage's RequestApproval; resume from `resume_step`.
    Paused {
        /// Pass id the pass ran under.
        pass_id: String,
        /// Context at the pause point: the POST-stage context — the pausing
        /// stage already ran and returned `next`, and `resume()` re-enters
        /// that stage with this context, so stages must tolerate being
        /// re-run with their own output. (Failed checkpoints deliberately
        /// carry the PRE-stage context: `recover()` re-runs the failed step
        /// from the input it originally received.)
        context: C,
        /// Step that requested approval; resume re-runs this step.
        resume_step: usize,
    },
    /// Failed at a named step (§5).
    Failed(Failure<C>),
}

impl<C> Outcome<C> {
    /// Derive the lifecycle state (§9.1); exhaustive match.
    pub fn lifecycle(&self) -> Lifecycle {
        match self {
            Self::Success { .. } => Lifecycle::Done,
            Self::Paused { .. } => Lifecycle::PausedForApproval,
            Self::Failed(_) => Lifecycle::Failed,
        }
    }
}

/// Why a pass failed (§5): stage failure vs executor failure, both with a
/// deterministic message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowError {
    /// A stage failed (§9.1 named-step failure).
    StageFailed {
        /// Stable name of the failing stage.
        step: &'static str,
        /// Deterministic failure message.
        message: String,
    },
    /// The executor rejected an effect (§9.2 recovery point).
    Effect {
        /// Pass id under which the effect ran.
        pass_id: String,
        /// 0-based step index of the effect.
        step_seq: usize,
        /// Deterministic failure message.
        message: String,
    },
}

impl fmt::Display for FlowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StageFailed { step, message } => write!(f, "stage {step} failed: {message}"),
            Self::Effect {
                pass_id,
                step_seq,
                message,
            } => {
                write!(
                    f,
                    "effect at step {step_seq} of pass {pass_id} failed: {message}"
                )
            }
        }
    }
}

impl std::error::Error for FlowError {}
