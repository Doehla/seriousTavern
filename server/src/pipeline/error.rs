//! Pipeline errors (§6.1; 0009-T4 D4): a closed enum with a hand-rolled
//! Display — no thiserror, no `std::error::Error` impl (precedent:
//! [`crate::flow::journal::JournalError`]). Every variant names the failure
//! site; invalid tracker output is NEVER silent (no default-tracker write).

use std::fmt;

use crate::flow::FlowError;
use crate::llm::LlmError;

/// Why a per-turn pipeline run failed (0009-T4 D4). Closed: no variant may
/// be added without a matching named-failure path in a stage or finalize.
/// `Debug` only — [`LlmError`] is itself Debug-only (no Clone/PartialEq),
/// so tests match variants with `matches!` and pin messages via Display.
#[derive(Debug)]
pub enum PipelineError {
    /// Tracker output rejected at a named field (dotted path from the root,
    /// e.g. `topics.primaryTopic` or `characters[0].outfit`): missing
    /// required key, wrong-typed value, or unknown key.
    TrackerInvalid {
        /// Field path the validator refused.
        field: String,
    },
    /// Tracker output is not a JSON object at all (top-level shape mismatch
    /// against the user-approved schema).
    TrackerSchemaMismatch,
    /// Summary model output was empty or whitespace-only (§6.1: summary is
    /// user-facing; an empty summary is a named failure, not a blank write).
    SummaryEmpty,
    /// A model call failed (transport/decode/role resolution); the LlmError
    /// is mapped, never swallowed (D4 guardrail).
    ModelCall(LlmError),
    /// A stage failed on the flow spine (§9.1 named-step failure).
    StageFailed(FlowError),
    /// Caller-supplied pass id violates the §1.2 word-segment grammar
    /// (`^[a-z][a-z0-9_]*$`), so it can never name a journal sidecar.
    PassIdInvalid(String),
}

impl fmt::Display for PipelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TrackerInvalid { field } => write!(f, "invalid tracker field: {field}"),
            Self::TrackerSchemaMismatch => {
                write!(f, "tracker output is not a JSON object (schema mismatch)")
            }
            Self::SummaryEmpty => write!(f, "summary output is empty"),
            Self::ModelCall(e) => write!(f, "model call failed: {e}"),
            Self::StageFailed(e) => write!(f, "{e}"),
            Self::PassIdInvalid(id) => write!(f, "invalid pass id: {id:?}"),
        }
    }
}
