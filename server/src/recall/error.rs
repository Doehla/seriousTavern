//! [`RecallError`]: the closed §6.4 recall failure vocabulary
//! (hand-rolled closed enum, no thiserror — memory/error.rs convention).

use std::fmt;

use crate::chronicle::ChronicleError;
use crate::llm::LlmError;
use crate::memory::MemoryError;
use crate::memory::UnitKind;

/// Why a recall step was refused — named reasons with deterministic
/// Display. Closed set (t5-brief "Error vocabulary"): the vocabulary of
/// §6.4 failures, nothing more.
#[derive(Debug)]
pub enum RecallError {
    /// Memory-table failure (embedding/salience/summary DAL passthrough).
    Memory(MemoryError),
    /// Chronicle failure (hot-window query passthrough).
    Chronicle(ChronicleError),
    /// An embedding write vector is empty or carries a non-finite entry
    /// (mirrors the [`crate::memory`] write guards, dal.rs:196-210).
    BadVector { raw: String },
    /// An exact-ID reference names a unit with no embedding row —
    /// fixed-knowledge lore lookups refuse dangling pointers by name.
    MissingEmbedding { kind: UnitKind, id: String },
    /// The hot-window retrieval surface is malformed (e.g. a scope that
    /// can never carry a `day_range` clause); named, never a full scan.
    InvalidWindow { reason: String },
    /// The embedding model call failed (transport/HTTP/decode/role) on
    /// the write path. Brief-vocabulary extension: the closed 5-variant
    /// set has no slot for an upstream LLM failure, and the write path
    /// (D-7/D-8) necessarily calls `client.embed`. Mirrors the T4
    /// precedent `pipeline::PipelineError::ModelCall(LlmError)`
    /// (pipeline/error.rs:30-32) — the only in-repo precedent for an
    /// `LlmError` crossing a domain boundary. LlmError is Debug-only.
    Embed(LlmError),
}

impl fmt::Display for RecallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(e) => write!(f, "memory error: {e}"),
            Self::Chronicle(e) => write!(f, "chronicle error: {e}"),
            Self::BadVector { raw } => write!(f, "bad embedding vector: {raw}"),
            Self::MissingEmbedding { kind, id } => {
                write!(f, "missing embedding for {} `{id}`", kind.as_str())
            }
            Self::InvalidWindow { reason } => write!(f, "invalid recall window: {reason}"),
            Self::Embed(e) => write!(f, "embedding model call failed: {e}"),
        }
    }
}

impl std::error::Error for RecallError {}

impl From<MemoryError> for RecallError {
    fn from(e: MemoryError) -> Self {
        Self::Memory(e)
    }
}

impl From<ChronicleError> for RecallError {
    fn from(e: ChronicleError) -> Self {
        Self::Chronicle(e)
    }
}

impl From<LlmError> for RecallError {
    fn from(e: LlmError) -> Self {
        Self::Embed(e)
    }
}
