//! [`ChronicleError`]: the named chronicle failure modes (§1.5, OQ-6).

use std::fmt;

use crate::store::StoreError;

// --- errors ----------------------------------------------------------------------

/// Chronicle-layer failures, hand-rolled (store convention; no thiserror).
#[derive(Debug)]
pub enum ChronicleError {
    /// `scope` violates the §1.2 word-segment grammar.
    InvalidScope { value: String },
    /// `type` violates the §1.2 word-segment grammar.
    InvalidType { value: String },
    /// `visibility` TEXT is not a known [`Visibility`] (OQ-6 strictness).
    InvalidVisibility { value: String },
    /// `provenance` TEXT is not a known [`Provenance`] (OQ-6 strictness).
    InvalidProvenance { value: String },
    /// Payload does not serialize to a TEXT column value.
    PayloadSerialization(String),
    /// Duplicate `(pass_id, step_seq)` (OQ-5): a duplicate id means the
    /// caller replayed without rewinding — a bug worth surfacing.
    DuplicateId { id: String },
    /// Store-layer failure (SQL/engine/io), message preserved.
    Store(StoreError),
}

impl fmt::Display for ChronicleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChronicleError::InvalidScope { value } => {
                write!(f, "invalid scope `{value}` (grammar: [a-z][a-z0-9_]*)")
            }
            ChronicleError::InvalidType { value } => {
                write!(f, "invalid type `{value}` (grammar: [a-z][a-z0-9_]*)")
            }
            ChronicleError::InvalidVisibility { value } => {
                write!(f, "unknown visibility `{value}`")
            }
            ChronicleError::InvalidProvenance { value } => {
                write!(f, "unknown provenance `{value}`")
            }
            ChronicleError::PayloadSerialization(e) => {
                write!(f, "payload does not serialize: {e}")
            }
            ChronicleError::DuplicateId { id } => {
                write!(
                    f,
                    "duplicate chronicle id `{id}` (OQ-5: replay without rewind?)"
                )
            }
            ChronicleError::Store(e) => write!(f, "store error: {e}"),
        }
    }
}

impl std::error::Error for ChronicleError {}

impl From<StoreError> for ChronicleError {
    fn from(e: StoreError) -> Self {
        ChronicleError::Store(e)
    }
}
