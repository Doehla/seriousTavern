//! [`MemoryError`]: the named §6.3 memory-store failure modes
//! (hand-rolled closed enum, no thiserror — lore/errors.rs convention).

use std::fmt;

use crate::store::StoreError;

/// Why a memory-table write/read was refused — named reasons with
/// deterministic Display. Closed set (brief D-1..D-7): the vocabulary
/// of §6.3 failures, nothing more.
#[derive(Debug)]
pub enum MemoryError {
    /// A `unit_kind` cell is neither `lore` nor `summary` (closed set —
    /// `chat` is reserved for the D1 chat table, 0009:40).
    BadUnitKind { raw: String },
    /// The first write pinned the store's embedding dim; a later write
    /// carries a different dim (D-1: first write pins dim per store).
    DimMismatch { expected: usize, got: usize },
    /// An embedding cell is corrupt: not a JSON array, a non-number or
    /// non-finite entry, or a length disagreeing with the `dim` column
    /// (strict row helpers refuse loudly; also an empty write vector —
    /// dim 0 is not an embedding).
    BadEmbedding { raw: String },
    /// A `dim` cell is missing or not a positive integer (dim ≥ 1 —
    /// dim 0 is not an embedding; corrupt row, the pin invariant is
    /// unrepresentable without it).
    BadDim { raw: String },
    /// A summary drill-down targets a `summary_id` with no row.
    UnknownSummary { id: String },
    /// A summary tier outside {1,2,3}: tier 0 = chronicle (no rows),
    /// ≥4 unset (§6.5). Validated in code (ThreadStatus precedent), no
    /// SQL CHECK.
    BadTier { tier: i64 },
    /// A `source_ids` cell is not a JSON array of strings — provenance
    /// corrupt, drill-down to tier 0 would break (AC6).
    BadSourceIds { raw: String },
    /// A soul `payload` cell is not valid JSON (internal shape owned by
    /// T6/§8 — T3 stores it opaquely; even invalid JSON is refused).
    BadSoulPayload { raw: String },
    /// Store-layer failure (query/DDL passthrough — engine refusals
    /// like a duplicate PK ride this, no named variant).
    Store(StoreError),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadUnitKind { raw } => {
                write!(f, "unknown unit kind `{raw}`: expected `lore` or `summary`")
            }
            Self::DimMismatch { expected, got } => write!(
                f,
                "embedding dim mismatch: store pinned {expected}, got {got}"
            ),
            Self::BadEmbedding { raw } => write!(f, "corrupt embedding cell: `{raw}`"),
            Self::BadDim { raw } => write!(f, "corrupt dim cell: `{raw}`"),
            Self::UnknownSummary { id } => write!(f, "unknown summary `{id}`"),
            Self::BadTier { tier } => {
                write!(f, "invalid summary tier {tier}: expected 1, 2, or 3")
            }
            Self::BadSourceIds { raw } => write!(f, "corrupt source_ids cell: `{raw}`"),
            Self::BadSoulPayload { raw } => write!(f, "corrupt soul payload cell: `{raw}`"),
            Self::Store(e) => write!(f, "store error: {e}"),
        }
    }
}

impl std::error::Error for MemoryError {}
