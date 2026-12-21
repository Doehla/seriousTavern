//! [`RulesError`]: the named rule-repository failure modes (§3.2/§1.2).
//! Hand-rolled enum + Display + `std::error::Error` + conversions
//! (tombstone.rs style; minimal-deps house rule — no thiserror).

use std::fmt;

use crate::ids::IdError;
use crate::store::StoreError;
use crate::tombstone::TombstoneError;

/// Why a rule operation was refused — named reasons with deterministic
/// Display (scope/lore error convention). Every variant names the
/// offending raw id/string verbatim so callers (and tests) never
/// string-match blindly.
#[derive(Debug)]
pub enum RulesError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including the apply-time gate's
    /// [`IdError::UnresolvedRefs`], which names every missing id
    /// (sorted, deduped, §1.2).
    Id(IdError),
    /// An id text (from stored data) failed [`crate::ids::EntityId::parse`].
    MalformedId { raw: String },
    /// A rule module id was assigned twice (PK collision, named up front).
    DuplicateModule { module_id: String },
    /// A rule entry id was assigned twice (PK collision, named up front).
    DuplicateEntry { entry_id: String },
    /// An entry id's kind segment is not one of the three registered rule
    /// kinds (`check`/`tracker`/`procedure`) — §3.2 kind mismatch.
    BadKind { raw: String },
    /// Stored provenance text is neither `baseline` nor `campaign` (§3.2).
    BadProvenance { raw: String },
    /// An entry referenced a module id that does not exist (§3.2).
    UnknownModule { module_id: String },
    /// A stored JSON body/refs cell did not parse (§3.2 body contract).
    InvalidBody { raw: String },
}

impl fmt::Display for RulesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::MalformedId { raw } => write!(f, "malformed rule id `{raw}`"),
            Self::DuplicateModule { module_id } => {
                write!(f, "rule module `{module_id}` already exists")
            }
            Self::DuplicateEntry { entry_id } => {
                write!(f, "rule entry `{entry_id}` already exists")
            }
            Self::BadKind { raw } => write!(
                f,
                "rule entry `{raw}`: kind segment must be \
                 `check`, `tracker`, or `procedure`"
            ),
            Self::BadProvenance { raw } => write!(
                f,
                "unknown rule provenance `{raw}`: expected `baseline` or `campaign`"
            ),
            Self::UnknownModule { module_id } => {
                write!(f, "unknown rule module `{module_id}`")
            }
            Self::InvalidBody { raw } => {
                write!(f, "invalid rule JSON body `{raw}`")
            }
        }
    }
}

impl std::error::Error for RulesError {}

impl From<StoreError> for RulesError {
    fn from(e: StoreError) -> Self {
        RulesError::Store(e)
    }
}

impl From<IdError> for RulesError {
    fn from(e: IdError) -> Self {
        RulesError::Id(e)
    }
}

impl From<TombstoneError> for RulesError {
    fn from(e: TombstoneError) -> Self {
        match e {
            TombstoneError::Store(e) => RulesError::Store(e),
            TombstoneError::Id(e) => RulesError::Id(e),
        }
    }
}
