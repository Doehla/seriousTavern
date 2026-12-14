//! [`AssemblyError`]: the closed §6.6 assembly failure vocabulary
//! (hand-rolled closed enum, no thiserror — prompt_config/mod.rs:108-173
//! convention).

use std::fmt;

use crate::flow::FlowError;
use crate::memory::MemoryError;
use crate::prompt_config::PromptConfigError;

use super::types::Layer;

/// Why an assembly step was refused — named reasons with deterministic
/// Display. Closed set (t7-brief "Error vocabulary"): the vocabulary of
/// §6.6 failures, nothing more.
#[derive(Debug)]
pub enum AssemblyError {
    /// Prompt-template resolution failure (T2 passthrough).
    Template(PromptConfigError),
    /// Memory-table failure (tier-summary read passthrough).
    Memory(MemoryError),
    /// A template block declares a slot with no supplied value (and no
    /// automatic source) — assembly refuses rather than guessing.
    SlotUnfilled {
        /// The offending slot name.
        slot: String,
    },
    /// Droppables exhausted and the never-droppable state (tracker +
    /// authoritative) alone exceeds the derived budget.
    BudgetUnfittable {
        /// Layer that still carries the unfittable remainder.
        layer: Layer,
        /// Tokens required by the surviving (non-droppable) items.
        required: u32,
        /// The derived total budget it breached.
        budget: u32,
    },
    /// Stage-adapter failure (pass wiring only; pure core never emits).
    StageFailed(FlowError),
}

impl fmt::Display for AssemblyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Template(e) => write!(f, "prompt-config error: {e}"),
            Self::Memory(e) => write!(f, "memory error: {e}"),
            Self::SlotUnfilled { slot } => write!(f, "unfilled slot `{slot}`"),
            Self::BudgetUnfittable {
                layer,
                required,
                budget,
            } => {
                write!(
                    f,
                    "layer {} needs {required} tokens, budget {budget}",
                    layer.as_str()
                )
            }
            Self::StageFailed(e) => write!(f, "stage failed: {e}"),
        }
    }
}

impl std::error::Error for AssemblyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Template(e) => Some(e),
            Self::Memory(e) => Some(e),
            Self::StageFailed(e) => Some(e),
            _ => None,
        }
    }
}

impl From<PromptConfigError> for AssemblyError {
    fn from(e: PromptConfigError) -> Self {
        Self::Template(e)
    }
}

impl From<MemoryError> for AssemblyError {
    fn from(e: MemoryError) -> Self {
        Self::Memory(e)
    }
}

impl From<FlowError> for AssemblyError {
    fn from(e: FlowError) -> Self {
        Self::StageFailed(e)
    }
}
