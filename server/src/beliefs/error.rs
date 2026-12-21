//! [`BeliefError`]: the named belief-record failure modes (§5.3, task
//! 0008-T3). Hand-rolled enum + Display + `std::error::Error` +
//! conversions (threads/error.rs convention; minimal-deps house rule —
//! no thiserror). Every variant names the offending raw id/string
//! verbatim so callers (and tests) never string-match blindly.

use std::fmt;

use crate::ids::IdError;
use crate::store::StoreError;
use crate::tombstone::TombstoneError;

/// Why a belief operation was refused — named reasons with
/// deterministic Display.
#[derive(Debug)]
pub enum BeliefError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including the duplicate-id guard's
    /// [`IdError::DuplicateId`], which names the clashing id.
    Id(IdError),
    /// A belief id text failed [`crate::ids::EntityId::parse`] or its
    /// domain segment is not `belief` (`belief` is a registered §1.2
    /// domain; threads `BadThreadId` gate precedent).
    BadBeliefId { raw: String },
    /// A stored `subject` cell is corrupt: not valid strict JSON, no
    /// `kind` tag, unknown `kind`, or missing/wrong-typed anchor keys
    /// (read-side refusal — the typed [`crate::beliefs::BeliefSubject`]
    /// makes bad shapes unrepresentable at the write boundary; threads
    /// `BadObjective` precedent).
    BadSubject { raw: String },
    /// The subject passed grammar but its anchor ref names a dead
    /// `edge`/`char`/`org`/`item` row. `id` is the belief id, `raw`
    /// the offending ref. (`chronicle` pairs refuse via
    /// [`BeliefError::UnknownChronicleSubject`]; `rep` refs refuse via
    /// [`BeliefError::UnknownRepSubject`]/[`BeliefError::RetiredRepSubject`]
    /// since the T4 flip of tension T3-a; `pred` refs are
    /// GRAMMAR-ONLY — tension T3-f, no liveness to gate.)
    UnknownSubject { id: String, raw: String },
    /// A subject `chronicle` anchor's `(pass_id, step_seq)` PK pair is
    /// absent from the `chronicle` table (write-time gate — the derived
    /// row id `{pass_id}#{step_seq}` is not an `EntityId`, so the
    /// pair is excluded from the EntityId-shaped dangling report,
    /// tension T3-e).
    UnknownChronicleSubject { pass_id: String, step_seq: i64 },
    /// A subject `rep` anchor names a rep record that was never
    /// created (write-time gate; the T4 flip of tension T3-a — rep
    /// refs are liveness-gated vs the `rep` table and participate in
    /// the dangling report; unknown ≠ retired, §1.2). `id` is the
    /// belief id, `raw` the offending ref.
    UnknownRepSubject { id: String, raw: String },
    /// A subject `rep` anchor names a RETIRED rep record (tombstoned
    /// — retired ≠ missing, §1.2; the write gate refuses retired refs
    /// with this distinct named error, mirroring the reputation
    /// module's unknown-vs-retired split).
    RetiredRepSubject { id: String, raw: String },
    /// `holder` is not a valid id, or is not in a `char`/`org` domain
    /// (threads `BadGiver` precedent; org-level beliefs are
    /// first-class, §5.3 — domain check only, no second mechanism).
    BadHolder { raw: String },
    /// `holder` passed grammar but names a dead char/org row. `id` is
    /// the belief id, `raw` the offending ref.
    UnknownHolder { id: String, raw: String },
    /// A stored `stance` cell is not a closed-enum token (read-side
    /// refusal — [`crate::beliefs::BeliefStance`] is typed at the
    /// write boundary; the only firing site is a raw-seeded row).
    BadStance { raw: String },
    /// A `scope_anchor` is not a valid `scope.*` id.
    BadScopeAnchor { raw: String },
    /// `scope_anchor` passed grammar but names a dead scope instance.
    /// `id` is the belief id, `raw` the offending ref (edges
    /// `UnknownScopeRef` precedent).
    UnknownScopeAnchor { id: String, raw: String },
    /// A `visibility` cell is not `gm`/`player` (read-side refusal —
    /// typed [`crate::visibility::Visibility`] at the write boundary).
    BadVisibility { raw: String },
    /// A belief id was assigned twice (PK collision, named up front).
    DuplicateBelief { id: String },
    /// A write/update/retire/evidence-append targeted a belief row
    /// that does not exist (retired rows are deleted — retirement
    /// semantics, §1.8).
    UnknownBelief { id: String },
    /// A stored `belief_evidence` cell is corrupt: bad seq/step_seq
    /// integer or unknown provenance token (read-side refusal — the
    /// append path is typed; the only firing site is a raw-seeded row).
    BadEvidence { raw: String },
    /// An evidence append's `(pass_id, step_seq)` pair is absent from
    /// the `chronicle` table (write-time gate; chronicle refs are not
    /// `EntityIds`, tension T3-e).
    UnknownChronicleEvidence { pass_id: String, step_seq: i64 },
}

impl fmt::Display for BeliefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::BadBeliefId { raw } => {
                write!(f, "belief id `{raw}`: domain segment must be `belief`")
            }
            Self::BadSubject { raw } => {
                write!(f, "corrupt belief subject cell: {raw}")
            }
            Self::UnknownSubject { id, raw } => {
                write!(f, "belief `{id}` subject references unknown record `{raw}`")
            }
            Self::UnknownChronicleSubject { pass_id, step_seq } => write!(
                f,
                "belief subject references unknown chronicle record `{pass_id}#{step_seq}`"
            ),
            Self::UnknownRepSubject { id, raw } => {
                write!(
                    f,
                    "belief `{id}` subject references unknown rep record `{raw}`"
                )
            }
            Self::RetiredRepSubject { id, raw } => {
                write!(
                    f,
                    "belief `{id}` subject references retired rep record `{raw}`"
                )
            }
            Self::BadHolder { raw } => {
                write!(f, "belief holder `{raw}`: must be a `char.*` or `org.*` id")
            }
            Self::UnknownHolder { id, raw } => {
                write!(f, "belief `{id}` holder references unknown record `{raw}`")
            }
            Self::BadStance { raw } => write!(
                f,
                "corrupt belief stance cell `{raw}`: expected held/disbelieved/uncertain"
            ),
            Self::BadScopeAnchor { raw } => {
                write!(f, "belief scope_anchor `{raw}`: must be a `scope.*` id")
            }
            Self::UnknownScopeAnchor { id, raw } => write!(
                f,
                "belief `{id}` scope_anchor references unknown scope instance `{raw}`"
            ),
            Self::BadVisibility { raw } => write!(
                f,
                "corrupt belief visibility cell `{raw}`: expected gm/player"
            ),
            Self::DuplicateBelief { id } => write!(f, "belief `{id}` already exists"),
            Self::UnknownBelief { id } => write!(f, "unknown belief `{id}`"),
            Self::BadEvidence { raw } => {
                write!(f, "corrupt belief evidence cell: {raw}")
            }
            Self::UnknownChronicleEvidence { pass_id, step_seq } => write!(
                f,
                "belief evidence references unknown chronicle record `{pass_id}#{step_seq}`"
            ),
        }
    }
}

impl std::error::Error for BeliefError {}

impl From<StoreError> for BeliefError {
    fn from(e: StoreError) -> Self {
        BeliefError::Store(e)
    }
}

impl From<IdError> for BeliefError {
    fn from(e: IdError) -> Self {
        BeliefError::Id(e)
    }
}

impl From<TombstoneError> for BeliefError {
    fn from(e: TombstoneError) -> Self {
        match e {
            TombstoneError::Store(e) => BeliefError::Store(e),
            TombstoneError::Id(e) => BeliefError::Id(e),
        }
    }
}
