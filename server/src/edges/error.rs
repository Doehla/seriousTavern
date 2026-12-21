//! [`EdgeError`]: the named relationship-edge failure modes
//! (§4.2/§1.2/§1.6/§3.3). Hand-rolled enum + Display + `std::error::Error` +
//! conversions (characters/error.rs convention; minimal-deps house rule —
//! no thiserror). Every variant names the offending raw id/string verbatim
//! so callers (and tests) never string-match blindly.

use std::fmt;

use crate::ids::IdError;
use crate::store::StoreError;
use crate::tombstone::TombstoneError;

/// Why an edge operation was refused — named reasons with
/// deterministic Display.
#[derive(Debug)]
pub enum EdgeError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including tombstone retirement mapping
    /// ([`crate::tombstone::TombstoneError::Id`]).
    Id(IdError),
    /// An id text (from stored data) failed [`crate::ids::EntityId::parse`].
    MalformedId { raw: String },
    /// An edge id's domain segment is not `rel` (§4.2/§1.2).
    BadDomain { raw: String },
    /// An edge id's kind segment is not `edge` (§4.2/§1.2: edges live
    /// at `rel.edge.*`).
    BadKindSegment { raw: String },
    /// An endpoint (`from_id`/`to_id`) is not a `char.*` or `org.*`
    /// id (§4.2 endpoint domains; existence resolution — char at T2,
    /// org at T4 — is the caller's named [`Self::UnknownEndpoint`]).
    BadEndpoint { raw: String },
    /// An endpoint (`char.*` or `org.*`) does not resolve to a live
    /// row — characters (T2 archetype_ref precedent) or orgs (T4 D2).
    UnknownEndpoint { id: String, endpoint: String },
    /// The relation `kind` violates the §1.2 word-segment grammar —
    /// grammar check ONLY, never a hard-coded enum (§4.2: relation
    /// types are registered data, extensible by registration).
    BadKind { raw: String },
    /// An edge `visibility` string is not `gm`/`player` (§1.6;
    /// [`crate::visibility::Visibility::parse`]) — the edge record
    /// carries its OWN tag (§4.2).
    BadVisibility { raw: String },
    /// An edge id was assigned twice (PK collision, named up front).
    DuplicateEdge { id: String },
    /// A write/update/retire targeted a row that does not exist.
    UnknownEdge { id: String },
    /// An [`crate::edges::update_edge`] call carried no changed
    /// field (both `kind` and `strength` `None`) — an evolution row
    /// requires at least one dated change (§4.2).
    NoChange { id: String },
    /// A `scope_ref` is not a `scope.*` id (§3.3 anchoring).
    BadScopeRef { raw: String },
    /// A `scope_ref` does not resolve to a live scope instance
    /// (§3.3; T2 `update_state` location precedent).
    UnknownScopeRef { id: String, scope_ref: String },
    /// A `belief_ref` is not a `belief.*` id (§5 seam; grammar first —
    /// liveness is [`EdgeError::UnknownBeliefRef`, 0008-T3 D4]).
    BadBeliefRef { raw: String },
    /// A `belief_ref` does not resolve to a LIVE belief row
    /// (§5.3; 0008-T3 D4 — create-only gate: [`update_edge`] never
    /// touches `belief_ref`, so the ref is write-once and the update
    /// path needs no gate. Retired-vs-missing at WRITE is uniform with
    /// every other write gate: a tombstoned belief is not in
    /// `beliefs` (retirement deletes), same mechanism as a retired
    /// char endpoint; retired refs in the DANGLING report arise only
    /// from retirement after edge creation).
    UnknownBeliefRef { id: String, belief_ref: String },
    /// A stored `believed_by` cell is not a JSON array of strings
    /// (§4.2 witness list).
    InvalidBelievedBy { raw: String },
    /// A `believed_by` entry is not a `char.*`/`org.*` id (§4.2
    /// witness domains; char witness existence is dangling-report
    /// territory only — not write-gated).
    BadWitness { raw: String },
}

impl fmt::Display for EdgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::MalformedId { raw } => write!(f, "malformed edge id `{raw}`"),
            Self::BadDomain { raw } => {
                write!(f, "edge id `{raw}`: domain segment must be `rel`")
            }
            Self::BadKindSegment { raw } => {
                write!(f, "edge id `{raw}`: kind segment must be `edge`")
            }
            Self::BadEndpoint { raw } => {
                write!(f, "edge endpoint `{raw}`: must be a `char.*` or `org.*` id")
            }
            Self::UnknownEndpoint { id, endpoint } => {
                write!(f, "edge `{id}` references unknown endpoint `{endpoint}`")
            }
            Self::BadKind { raw } => write!(
                f,
                "edge kind `{raw}`: must be a word segment (relation kinds are \
                 open registered data, never hard-coded)"
            ),
            Self::BadVisibility { raw } => write!(
                f,
                "invalid edge visibility `{raw}`: expected `gm` or `player`"
            ),
            Self::DuplicateEdge { id } => {
                write!(f, "edge `{id}` already exists")
            }
            Self::UnknownEdge { id } => write!(f, "unknown edge `{id}`"),
            Self::NoChange { id } => {
                write!(f, "edge `{id}`: update carried no changed field")
            }
            Self::BadScopeRef { raw } => {
                write!(f, "edge scope_ref `{raw}`: must be a `scope.*` id")
            }
            Self::UnknownScopeRef { id, scope_ref } => write!(
                f,
                "edge `{id}` references unknown scope instance `{scope_ref}`"
            ),
            Self::BadBeliefRef { raw } => {
                write!(f, "edge belief_ref `{raw}`: must be a `belief.*` id")
            }
            Self::UnknownBeliefRef { id, belief_ref } => {
                write!(f, "edge `{id}` references unknown belief `{belief_ref}`")
            }
            Self::InvalidBelievedBy { raw } => write!(
                f,
                "invalid `believed_by` `{raw}`: expected a JSON array of strings"
            ),
            Self::BadWitness { raw } => {
                write!(f, "edge witness `{raw}`: must be a `char.*` or `org.*` id")
            }
        }
    }
}

impl std::error::Error for EdgeError {}

impl From<StoreError> for EdgeError {
    fn from(e: StoreError) -> Self {
        EdgeError::Store(e)
    }
}

impl From<IdError> for EdgeError {
    fn from(e: IdError) -> Self {
        EdgeError::Id(e)
    }
}

impl From<TombstoneError> for EdgeError {
    fn from(e: TombstoneError) -> Self {
        match e {
            TombstoneError::Store(e) => EdgeError::Store(e),
            TombstoneError::Id(e) => EdgeError::Id(e),
        }
    }
}
