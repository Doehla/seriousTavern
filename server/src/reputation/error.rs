//! [`RepError`]: the named reputation failure modes (§5.4, task
//! 0008-T4). Hand-rolled enum + Display + `std::error::Error` +
//! conversions (beliefs/error.rs convention; minimal-deps house rule
//! — no thiserror). Every variant names the offending raw id/string
//! verbatim so callers (and tests) never string-match blindly.

use std::fmt;

use crate::ids::IdError;
use crate::store::StoreError;
use crate::tombstone::TombstoneError;

/// Why a reputation operation was refused — named reasons with
/// deterministic Display.
#[derive(Debug)]
pub enum RepError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including the duplicate-id guard's
    /// [`IdError::DuplicateId`], which names the clashing id.
    Id(IdError),
    /// A rep id text failed [`crate::ids::EntityId::parse`] or its
    /// domain segment is not `rep` (`rep` is a registered §1.2
    /// domain; beliefs `BadBeliefId` gate precedent). The §1.2 slug
    /// grammar rejects numeric-only ids (first char `[a-z]`).
    BadRepId { raw: String },
    /// A rep id was assigned twice (PK collision, named up front).
    DuplicateRep { id: String },
    /// A rep ref names a row that does not exist (read/retire/
    /// projection targets; retired rows are deleted — retirement
    /// semantics, §1.8).
    UnknownRep { id: String },
    /// A rep ref names a TOMBSTONED row — retired ≠ missing
    /// (§1.2/§1.8): the id was retired, unlike a silent delete which
    /// would report missing.
    RetiredRep { id: String },
    /// A LIVE record already exists for the (holder, faction) pair
    /// (§5.4 L943-947: one live record per pair, write-time
    /// enforced — house rule: no FK/DB constraint, tension T4-d).
    /// Retired pairs do NOT block: re-record takes a fresh slug.
    PairTaken { holder: String, faction: String },
    /// `holder` is not a valid id, or is not in a `char`/`org`
    /// domain (D1; beliefs `BadHolder` precedent — grammar first,
    /// liveness last).
    InvalidHolder { raw: String },
    /// `holder` passed grammar but names a char/org row that does
    /// not exist (unknown — named distinctly from retired, D1).
    UnknownHolder { id: String, raw: String },
    /// `holder` passed grammar but names a TOMBSTONED char/org row
    /// (retired — named distinctly from unknown, D1).
    RetiredHolder { id: String, raw: String },
    /// `faction` is not a valid id, or is not in the `org` domain
    /// (D1: the viewing faction).
    InvalidFaction { raw: String },
    /// `faction` passed grammar but names an org row that does not
    /// exist (unknown — named distinctly from retired, D1).
    UnknownFaction { id: String, raw: String },
    /// `faction` passed grammar but names a TOMBSTONED org row
    /// (retired — named distinctly from unknown, D1).
    RetiredFaction { id: String, raw: String },
    /// A stored `visibility` cell is not `gm`/`player` (read-side
    /// refusal — typed [`crate::visibility::Visibility`] at the
    /// write boundary; beliefs `BadVisibility` precedent).
    BadVisibility { raw: String },
    /// A `rep.standing` chronicle payload is corrupt: not a JSON
    /// object, missing/wrong-typed `rep`/`delta`/`evidence`/
    /// `provenance`, a ZERO delta (zero explains nothing — threads
    /// `BadProgressPayload` precedent), or an unknown provenance
    /// token. Read-side refusal at the PROJECTION boundary — the
    /// whole view refuses, never silently under-counts (0008-D4).
    BadDeltaPayload { raw: String },
    /// A delta's evidence `(pass_id, step_seq)` pair — the causing
    /// chronicle record — is absent from the `chronicle` table
    /// (write-side gate mirrored at projection; chronicle refs are
    /// not `EntityIds`, beliefs `UnknownChronicleEvidence`
    /// precedent).
    UnknownDeltaEvidence { pass_id: String, step_seq: i64 },
}

impl fmt::Display for RepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::BadRepId { raw } => {
                write!(f, "rep id `{raw}`: domain segment must be `rep`")
            }
            Self::DuplicateRep { id } => write!(f, "rep `{id}` already exists"),
            Self::UnknownRep { id } => write!(f, "unknown rep `{id}`"),
            Self::RetiredRep { id } => write!(f, "rep `{id}` is retired"),
            Self::PairTaken { holder, faction } => write!(
                f,
                "live rep already exists for holder `{holder}` + faction `{faction}`"
            ),
            Self::InvalidHolder { raw } => {
                write!(f, "rep holder `{raw}`: must be a `char.*` or `org.*` id")
            }
            Self::UnknownHolder { id, raw } => {
                write!(f, "rep `{id}` holder references unknown record `{raw}`")
            }
            Self::RetiredHolder { id, raw } => {
                write!(f, "rep `{id}` holder references retired record `{raw}`")
            }
            Self::InvalidFaction { raw } => {
                write!(f, "rep faction `{raw}`: must be an `org.*` id")
            }
            Self::UnknownFaction { id, raw } => {
                write!(f, "rep `{id}` faction references unknown org `{raw}`")
            }
            Self::RetiredFaction { id, raw } => {
                write!(f, "rep `{id}` faction references retired org `{raw}`")
            }
            Self::BadVisibility { raw } => {
                write!(f, "corrupt rep visibility cell `{raw}`: expected gm/player")
            }
            Self::BadDeltaPayload { raw } => {
                write!(f, "corrupt rep.standing payload: {raw}")
            }
            Self::UnknownDeltaEvidence { pass_id, step_seq } => write!(
                f,
                "rep.standing evidence references unknown chronicle record `{pass_id}#{step_seq}`"
            ),
        }
    }
}

impl std::error::Error for RepError {}

impl From<StoreError> for RepError {
    fn from(e: StoreError) -> Self {
        RepError::Store(e)
    }
}

impl From<IdError> for RepError {
    fn from(e: IdError) -> Self {
        RepError::Id(e)
    }
}

impl From<TombstoneError> for RepError {
    fn from(e: TombstoneError) -> Self {
        match e {
            TombstoneError::Store(e) => RepError::Store(e),
            TombstoneError::Id(e) => RepError::Id(e),
        }
    }
}
