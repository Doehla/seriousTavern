//! [`CompactionError`]: the closed §6.5 compaction failure vocabulary
//! (hand-rolled closed enum, no thiserror — memory/error.rs convention;
//! t6-brief "Error vocabulary").

use std::fmt;

use crate::characters::CharacterError;
use crate::flow::FlowError;
use crate::llm::LlmError;
use crate::memory::MemoryError;

/// Why a compaction transition/soul update was refused — named reasons
/// with deterministic Display. Closed set (t6-brief "Error vocabulary"):
/// the vocabulary of §6.5 failures, nothing more.
#[derive(Debug)]
pub enum CompactionError {
    /// Memory-table failure (summary/soul DAL passthrough).
    Memory(MemoryError),
    /// Character-layer failure (soul char_id gate lookup passthrough).
    Character(CharacterError),
    /// The soul update names a char_id that resolves to no character —
    /// the T6 write-time gate (D-5; dal.rs:560-562 deferred it to T6):
    /// absent ⇒ named refusal, no upsert.
    UnknownCharacter { char_id: String },
    /// A summarization-model call failed (transport/HTTP/decode/role)
    /// mid-transition — the failed transition never commits (§6.5:1283-86).
    ModelCall(LlmError),
    /// A tier-transition stage failed inside the pass (§9.1 named failure).
    StageFailed(FlowError),
    /// A compaction plan is malformed (bad summary_id grammar, empty
    /// source set, …): named, never silent.
    InvalidPlan { reason: String },
}

impl fmt::Display for CompactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(e) => write!(f, "memory error: {e}"),
            Self::Character(e) => write!(f, "character error: {e}"),
            Self::UnknownCharacter { char_id } => {
                write!(f, "unknown character `{char_id}`: soul write refused")
            }
            Self::ModelCall(e) => write!(f, "summarization model call failed: {e}"),
            Self::StageFailed(e) => write!(f, "compaction stage failed: {e}"),
            Self::InvalidPlan { reason } => write!(f, "invalid compaction plan: {reason}"),
        }
    }
}

impl std::error::Error for CompactionError {}

impl From<MemoryError> for CompactionError {
    fn from(e: MemoryError) -> Self {
        Self::Memory(e)
    }
}

impl From<CharacterError> for CompactionError {
    fn from(e: CharacterError) -> Self {
        Self::Character(e)
    }
}

impl From<LlmError> for CompactionError {
    fn from(e: LlmError) -> Self {
        Self::ModelCall(e)
    }
}
