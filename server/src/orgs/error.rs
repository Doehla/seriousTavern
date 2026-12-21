//! [`OrgError`]: the named organization-record failure modes
//! (§4.3/§1.2/§1.6). Hand-rolled enum + Display + `std::error::Error` +
//! conversions (characters/error.rs convention; minimal-deps house rule
//! — no thiserror). Every variant names the offending raw id/string
//! verbatim so callers (and tests) never string-match blindly.

use std::fmt;

use crate::ids::IdError;
use crate::store::StoreError;
use crate::tombstone::TombstoneError;

/// Why an organization operation was refused — named reasons with
/// deterministic Display.
#[derive(Debug)]
pub enum OrgError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including the tombstone layer's id errors
    /// (characters `CharacterError::Id` precedent).
    Id(IdError),
    /// An id text (from stored data) failed [`crate::ids::EntityId::parse`].
    MalformedId { raw: String },
    /// An org id's domain segment is not `org` (§4.3/§1.2).
    BadDomain { raw: String },
    /// A kind value violates the §1.2 word-segment grammar, or disagrees
    /// with the id's kind segment (§4.3: the kind IS the id's kind
    /// segment — characters/rules `check_entry_id` precedent).
    BadKind { raw: String },
    /// A create-time `label` was the empty string (§4.3: every org
    /// carries a human-readable name; presence is enforced by the
    /// non-`Option` parameter + `NOT NULL` DDL, non-emptiness at
    /// runtime — checked FIRST in the create validation chain; T2
    /// NIT-1 lesson).
    EmptyLabel { id: String },
    /// An org id was assigned twice (PK collision, named up front).
    DuplicateOrg { id: String },
    /// A create-time `archetype_ref` does not resolve to a LIVE org row
    /// whose provenance is `baseline` (§4.3 two layers). SINGLE named
    /// error for both refusal cases (unknown ref AND non-baseline row —
    /// differs from characters' two variants, T4 brief D1).
    UnknownArchetype { id: String, archetype_ref: String },
    /// An org `visibility` string is not `gm`/`player` (§1.6;
    /// [`crate::visibility::Visibility::parse`]) — the record carries
    /// its OWN tag (§4.3).
    BadVisibility { raw: String },
    /// The `structure` blob does not match the §4.3 shape (not an
    /// object, or a field of the wrong type) — also the corrupt-row
    /// refusal for the stored column.
    BadStructure { raw: String },
    /// The `membership` blob does not parse as a JSON array of ids
    /// (§4.3 ordered list) — also the corrupt-row refusal.
    BadMembership { raw: String },
    /// A membership/structure char ref is not a `char.*` id or does not
    /// resolve to a LIVE character row (§4.3/D2 step 7 — one named
    /// error per class; a non-char ref can never resolve either).
    UnknownCharMember { id: String, member: String },
    /// A scope ref (org `scope_ref` or cohesion pressure scope) is not a
    /// `scope.*` id (§3.3; edges `BadScopeRef` precedent).
    BadScopeRef { raw: String },
    /// A scope ref (org `scope_ref` or cohesion pressure scope) does not
    /// resolve to a LIVE scope instance (§3.3; edges `UnknownScopeRef`
    /// precedent).
    UnknownScopeRef { id: String, scope_ref: String },
    /// The `cohesion_inputs` blob does not match the §4.3/D3 shape —
    /// also the corrupt-row refusal for the stored column.
    BadCohesionInputs { raw: String },
    /// A cohesion stock ref is not an `item.catalog.*` id (§4.3/D3;
    /// grammar gate — the existence gate lands as `UnknownStockRef`
    /// since T5).
    BadStockRef { raw: String },
    /// A cohesion stock `qty` is negative (§4.3/D3: integer ≥ 0 gated
    /// at T4; integer-ness is type-enforced).
    BadStockQty { raw: String },
    /// A cohesion stock ref does not resolve to a LIVE `item_catalog`
    /// row (§4.3/D3; existence-gated vs the items module since T5 —
    /// stock is catalog-only, owned rows never satisfy a stock ref).
    UnknownStockRef { id: String, stock_ref: String },
    /// A cohesion rep-seam ref is not a `rep.*` id (§4.3/D3; grammar
    /// gate — the existence gate lands as `UnknownRepRef` since the
    /// T4 flip of the grammar-only seam).
    BadRepRef { raw: String },
    /// A cohesion rep-seam ref does not resolve to a LIVE `rep` row
    /// (§4.3/D3; existence-gated vs the reputation table since T4 —
    /// grammar-first/liveness-last ordering mirrors the T5 stock gate;
    /// retired vs missing is classified by the dangling report).
    UnknownRepRef { id: String, rep_ref: String },
    /// A cohesion conflict ref does not resolve to a live edge row
    /// (§4.3/D3: existence-gated vs the edges table; NO kind check —
    /// discord/hostility filtering is consumer-side).
    UnknownConflictEdge { id: String, conflict: String },
    /// A cohesion pressure event ref does not resolve to a live event
    /// row (§4.3/D3: existence-gated vs the events table).
    UnknownPressureEvent { id: String, event: String },
    /// A cohesion pressure scope ref does not resolve to a live scope
    /// instance (§4.3/D3; same gate as org `scope_ref`).
    UnknownPressureScope { id: String, scope_ref: String },
    /// A create/update-time `cohesion_level` was the empty string
    /// (§4.3: the level is required data — free text, but present;
    /// simulation writes changes as chronicle events, §7).
    EmptyCohesionLevel { id: String },
    /// A write/update/retire targeted a row that does not exist.
    UnknownOrg { id: String },
    /// A write/update targeted a baseline (immutable) row — baseline
    /// org archetypes are content; edits go through the §9 pipeline
    /// proposal lifecycle (Phase 5+), never direct updates (§4.3;
    /// characters `ImmutableBaseline` precedent).
    ImmutableBaseline { id: String },
    /// An [`crate::orgs::update_org`] call carried no changed field
    /// (edges `NoChange` precedent — named refusal, not a silent
    /// no-op).
    NoChange { id: String },
}

impl fmt::Display for OrgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::MalformedId { raw } => write!(f, "malformed org id `{raw}`"),
            Self::BadDomain { raw } => {
                write!(f, "org id `{raw}`: domain segment must be `org`")
            }
            Self::BadKind { raw } => write!(
                f,
                "org `{raw}`: kind must be a word segment \
                 and match the id's kind segment"
            ),
            Self::EmptyLabel { id } => {
                write!(f, "org `{id}`: label must not be empty")
            }
            Self::DuplicateOrg { id } => write!(f, "org `{id}` already exists"),
            Self::UnknownArchetype { id, archetype_ref } => write!(
                f,
                "org `{id}` references unknown or non-baseline archetype `{archetype_ref}`"
            ),
            Self::BadVisibility { raw } => write!(
                f,
                "invalid org visibility `{raw}`: expected `gm` or `player`"
            ),
            Self::BadStructure { raw } => {
                write!(f, "invalid org structure `{raw}`")
            }
            Self::BadMembership { raw } => {
                write!(f, "invalid org membership `{raw}`")
            }
            Self::UnknownCharMember { id, member } => write!(
                f,
                "org `{id}` references unknown character `{member}` \
                 (membership/structure refs must resolve to live characters)"
            ),
            Self::BadScopeRef { raw } => {
                write!(f, "scope ref `{raw}`: domain segment must be `scope`")
            }
            Self::UnknownScopeRef { id, scope_ref } => write!(
                f,
                "org `{id}` references unknown scope instance `{scope_ref}`"
            ),
            Self::BadCohesionInputs { raw } => {
                write!(f, "invalid cohesion inputs `{raw}`")
            }
            Self::BadStockRef { raw } => write!(
                f,
                "invalid cohesion stock ref `{raw}`: expected an `item.catalog.*` id"
            ),
            Self::BadStockQty { raw } => {
                write!(
                    f,
                    "invalid cohesion stock qty `{raw}`: expected an integer >= 0"
                )
            }
            Self::UnknownStockRef { id, stock_ref } => write!(
                f,
                "org `{id}` cohesion stock `{stock_ref}` does not resolve to a live \
                 item catalog entry"
            ),
            Self::BadRepRef { raw } => {
                write!(f, "invalid cohesion rep ref `{raw}`: expected a `rep.*` id")
            }
            Self::UnknownRepRef { id, rep_ref } => write!(
                f,
                "org `{id}` cohesion rep `{rep_ref}` does not resolve to a live \
                 reputation record"
            ),
            Self::UnknownConflictEdge { id, conflict } => write!(
                f,
                "org `{id}` cohesion conflict `{conflict}` does not resolve to a live edge"
            ),
            Self::UnknownPressureEvent { id, event } => write!(
                f,
                "org `{id}` cohesion pressure event `{event}` does not resolve to a live event"
            ),
            Self::UnknownPressureScope { id, scope_ref } => write!(
                f,
                "org `{id}` cohesion pressure scope `{scope_ref}` does not resolve to a \
                 live scope instance"
            ),
            Self::EmptyCohesionLevel { id } => {
                write!(f, "org `{id}`: cohesion_level must not be empty")
            }
            Self::UnknownOrg { id } => write!(f, "unknown org `{id}`"),
            Self::ImmutableBaseline { id } => {
                write!(f, "org `{id}` is baseline content: immutable")
            }
            Self::NoChange { id } => {
                write!(f, "org `{id}`: update carried no changed field")
            }
        }
    }
}

impl std::error::Error for OrgError {}

impl From<StoreError> for OrgError {
    fn from(e: StoreError) -> Self {
        OrgError::Store(e)
    }
}

impl From<IdError> for OrgError {
    fn from(e: IdError) -> Self {
        OrgError::Id(e)
    }
}

impl From<TombstoneError> for OrgError {
    fn from(e: TombstoneError) -> Self {
        match e {
            TombstoneError::Store(e) => OrgError::Store(e),
            TombstoneError::Id(e) => OrgError::Id(e),
        }
    }
}
