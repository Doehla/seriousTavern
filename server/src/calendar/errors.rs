//! §3.4 named calendar errors: `CalendarError`/`StructureFault` are
//! re-exported from the shared crate (task 0015-T0b) — the single source.
//! The store-backed `CalendarStateError` below stays: it is coupled to
//! this crate's StoreError/IdError types (0011 read-side split).

use std::fmt;

pub use serious_tavern_shared::calendar::{CalendarError, StructureFault};

// --- calendar state errors (task 0006-T7; store-backed §3.4 state) ----------

/// Every way the store-backed calendar state can fail (§3.4 play state,
/// declarations, day entries). Hand-rolled per the minimal-deps house rule
/// (docs/code_rust.md), in the style of [`CalendarError`] above and the
/// rules/events error enums. Debug-only like its siblings: the wrapped
/// StoreError/IdError are neither Clone nor Eq.
#[derive(Debug)]
pub enum CalendarStateError {
    /// The store layer failed.
    Store(crate::store::StoreError),
    /// An id failed grammar/domain validation (stored-cell corruption;
    /// T6 symmetry — the tombstone index parses ids through the grammar).
    Id(crate::ids::IdError),
    /// A declaration id does not satisfy the `cal.*` id grammar.
    MalformedId { raw: String },
    /// A declaration id was already declared in this store.
    DuplicateDeclaration { cal_id: String },
    /// A stored structure blob does not parse as a calendar declaration.
    CorruptStructure { raw: String },
    /// An operation needing the play state ran before it was initialized.
    UninitializedState,
    /// A day number is negative (play state or entry placement).
    BadDay { day: i64 },
    /// Day-number arithmetic overflowed `i64` (unreachable at campaign
    /// scale; kept so surface operations stay total, never panicking —
    /// [`CalendarError::Overflow`] precedent).
    Overflow { day: i64 },
    /// A day advance requested zero days — no-ops are rejected by name.
    NoAdvance,
    /// A calendar entry referenced a non-`event.*` id.
    BadRefDomain { raw: String },
    /// A calendar entry referenced an event id no record exists for
    /// (apply-time gate; load-time classification lives in the report).
    UnknownEvent { event_id: String },
    /// The manifest carries no calendar-module selection.
    MissingSelection,
    /// The manifest selects a calendar module whose structure was never
    /// declared in this store.
    UndeclaredModule { cal_id: String },
}

impl fmt::Display for CalendarStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::MalformedId { raw } => write!(f, "malformed calendar id '{raw}'"),
            Self::DuplicateDeclaration { cal_id } => {
                write!(f, "calendar '{cal_id}' is already declared")
            }
            Self::CorruptStructure { raw } => {
                write!(f, "stored calendar structure does not parse: {raw}")
            }
            Self::UninitializedState => write!(f, "calendar play state is not initialized"),
            Self::BadDay { day } => write!(f, "day {day} is negative"),
            Self::Overflow { day } => {
                write!(f, "day-number arithmetic from {day} overflows i64")
            }
            Self::NoAdvance => write!(f, "day advance must not be zero"),
            Self::BadRefDomain { raw } => write!(f, "'{raw}' is not an event.* reference"),
            Self::UnknownEvent { event_id } => write!(f, "unknown event '{event_id}'"),
            Self::MissingSelection => write!(f, "manifest carries no calendar selection"),
            Self::UndeclaredModule { cal_id } => {
                write!(
                    f,
                    "calendar module '{cal_id}' is selected but never declared"
                )
            }
        }
    }
}

impl std::error::Error for CalendarStateError {}

impl From<crate::store::StoreError> for CalendarStateError {
    fn from(e: crate::store::StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<crate::ids::IdError> for CalendarStateError {
    fn from(e: crate::ids::IdError) -> Self {
        Self::Id(e)
    }
}

impl From<crate::tombstone::TombstoneError> for CalendarStateError {
    fn from(e: crate::tombstone::TombstoneError) -> Self {
        match e {
            crate::tombstone::TombstoneError::Store(e) => Self::Store(e),
            crate::tombstone::TombstoneError::Id(e) => Self::Id(e),
        }
    }
}
