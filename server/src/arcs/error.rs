//! [`ArcError`]: the named arc-record failure modes (§5.1, task
//! 0008). Hand-rolled enum + Display + `std::error::Error` +
//! conversions (characters/error.rs convention; minimal-deps house
//! rule — no thiserror). Every variant names the offending raw
//! id/string verbatim so callers (and tests) never string-match
//! blindly.

use std::fmt;

use crate::ids::IdError;
use crate::store::StoreError;
use crate::tombstone::TombstoneError;

/// Why an arc operation was refused — named reasons with
/// deterministic Display.
#[derive(Debug)]
pub enum ArcError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including the duplicate-id guard's
    /// [`IdError::DuplicateId`], which names the clashing id.
    Id(IdError),
    /// An arc id text failed [`crate::ids::EntityId::parse`] or its
    /// domain segment is not `arc` (edges `BadScopeRef` gate
    /// precedent; `arc` is a registered built-in domain).
    BadArcId { raw: String },
    /// `stakes` was empty — §5.1 "never prose-only": an arc must
    /// stake at least one ref (strict reading; tension T4).
    EmptyStakes,
    /// A stake entry is not a valid id, or is not in a stake domain
    /// (`scope`/`org`/`char`/`pred`). `pred.*` is grammar-only — no
    /// liveness table exists until T8/T9 (store/event.rs pred skip).
    BadStakeRef { raw: String },
    /// A stake entry passed grammar but names a dead ref: `scope.*`
    /// must hit a live scope instance, `org.*` a live org, `char.*`
    /// a live character. `id` is the arc id, `raw` the offending ref.
    UnknownStakeRef { id: String, raw: String },
    /// A participant entry is not a valid id, or is not in a
    /// participant domain (`char`/`org`; orgs validate_membership
    /// precedent).
    BadParticipantRef { raw: String },
    /// A participant entry passed grammar but names a dead char/org
    /// row. `id` is the arc id, `raw` the offending ref.
    UnknownParticipantRef { id: String, raw: String },
    /// A `linked_events` entry is corrupt: not a JSON object, unknown
    /// `kind` tag, missing keys, or wrong-typed values.
    BadLinkedEvent { raw: String },
    /// A linked `event.*` beat is absent from the `events` table
    /// (planned beats must resolve — store/event.rs).
    UnknownEventRef { id: String, raw: String },
    /// A linked chronicle record's `(pass_id, step_seq)` PK pair is
    /// absent from the `chronicle` table.
    UnknownChronicleRef {
        id: String,
        pass_id: String,
        step_seq: i64,
    },
    /// `scope_anchor` is not a valid id, or not in a scope domain
    /// (edges grammar-gate precedent).
    BadScopeAnchor { raw: String },
    /// `scope_anchor` passed grammar but names a dead scope instance.
    UnknownScopeAnchor { id: String, raw: String },
    /// `chapter_ref` is not a valid id, or not a `chapter.*` id.
    /// GRAMMAR-ONLY seam: no existence gate, no Unknown variant
    /// (0008-D6 — the chapter system is a later phase).
    BadChapterRef { raw: String },
    /// A write/update/retire targeted an arc row that does not exist
    /// (named-unknown-row refusal; every retire/update precedent has
    /// one — D3's list omitted it, D7 requires it).
    UnknownArc { id: String },
    /// An arc status transition is illegal (§5.1 closed lifecycle,
    /// T11 §2.1): ONLY Proposed/Active arcs may move to
    /// Resolved/Abandoned — nothing leaves Resolved/Abandoned (no
    /// re-resolve). `id` is the arc, `from`/`to` the status tokens
    /// verbatim.
    IllegalTransition {
        id: String,
        from: String,
        to: String,
    },
    /// A stored `visibility` TEXT is not `gm`/`player` (corrupt-row
    /// refusal on read; [`crate::visibility::Visibility::parse`] —
    /// characters `BadVisibility` precedent).
    BadVisibility { raw: String },
    /// A stored `status` TEXT is not one of the four closed status
    /// tokens (corrupt-row refusal on read; strict parse where TEXT
    /// meets types — 0008-D1 minimal validation).
    InvalidStatus { raw: String },
}

impl fmt::Display for ArcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::BadArcId { raw } => {
                write!(f, "arc id `{raw}`: domain segment must be `arc`")
            }
            Self::EmptyStakes => {
                write!(
                    f,
                    "arc stakes must not be empty: an arc is never prose-only"
                )
            }
            Self::BadStakeRef { raw } => write!(
                f,
                "invalid stake reference `{raw}`: expected a `scope`/`org`/`char`/`pred` id"
            ),
            Self::UnknownStakeRef { id, raw } => {
                write!(f, "arc `{id}` references unknown stake `{raw}`")
            }
            Self::BadParticipantRef { raw } => {
                write!(
                    f,
                    "invalid participant reference `{raw}`: expected a `char` or `org` id"
                )
            }
            Self::UnknownParticipantRef { id, raw } => {
                write!(f, "arc `{id}` references unknown participant `{raw}`")
            }
            Self::BadLinkedEvent { raw } => write!(
                f,
                "invalid linked event `{raw}`: expected \
                 {{\"kind\":\"chronicle\",\"pass_id\":string,\"step_seq\":integer}} or \
                 {{\"kind\":\"event\",\"id\":\"event.*\"}}"
            ),
            Self::UnknownEventRef { id, raw } => {
                write!(f, "arc `{id}` links unknown event `{raw}`")
            }
            Self::UnknownChronicleRef {
                id,
                pass_id,
                step_seq,
            } => write!(
                f,
                "arc `{id}` links unknown chronicle record `{pass_id}#{step_seq}`"
            ),
            Self::BadScopeAnchor { raw } => {
                write!(
                    f,
                    "invalid scope anchor `{raw}`: expected a scope-domain id"
                )
            }
            Self::UnknownScopeAnchor { id, raw } => {
                write!(f, "arc `{id}` references unknown scope anchor `{raw}`")
            }
            Self::BadChapterRef { raw } => {
                write!(
                    f,
                    "invalid chapter reference `{raw}`: expected a `chapter.*` id"
                )
            }
            Self::UnknownArc { id } => write!(f, "unknown arc `{id}`"),
            Self::IllegalTransition { id, from, to } => write!(
                f,
                "illegal arc status transition `{id}`: `{from}` -> `{to}` \
                 (only proposed/active arcs may resolve or abandon)"
            ),
            Self::BadVisibility { raw } => write!(
                f,
                "invalid arc visibility `{raw}`: expected `gm` or `player`"
            ),
            Self::InvalidStatus { raw } => write!(
                f,
                "invalid arc status `{raw}`: expected `proposed`/`active`/`resolved`/`abandoned`"
            ),
        }
    }
}

impl std::error::Error for ArcError {}

impl From<StoreError> for ArcError {
    fn from(e: StoreError) -> Self {
        ArcError::Store(e)
    }
}

impl From<IdError> for ArcError {
    fn from(e: IdError) -> Self {
        ArcError::Id(e)
    }
}

impl From<TombstoneError> for ArcError {
    fn from(e: TombstoneError) -> Self {
        match e {
            TombstoneError::Store(e) => ArcError::Store(e),
            TombstoneError::Id(e) => ArcError::Id(e),
        }
    }
}
