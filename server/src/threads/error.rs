//! [`ThreadError`]: the named thread-record failure modes (§5.2, task
//! 0008). Hand-rolled enum + Display + `std::error::Error` +
//! conversions (arcs/error.rs convention; minimal-deps house rule — no
//! thiserror). Every variant names the offending raw id/string verbatim
//! so callers (and tests) never string-match blindly.

use std::fmt;

use crate::ids::IdError;
use crate::store::StoreError;
use crate::tombstone::TombstoneError;

/// Why a thread operation was refused — named reasons with
/// deterministic Display.
#[derive(Debug)]
pub enum ThreadError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including the duplicate-id guard's
    /// [`IdError::DuplicateId`], which names the clashing id.
    Id(IdError),
    /// A thread id text failed [`crate::ids::EntityId::parse`] or its
    /// domain segment is not `thread` (`thread` is a registered
    /// built-in domain; arcs `BadArcId` gate precedent).
    BadThreadId { raw: String },
    /// `objective` was empty — §5.2 "machine-checkable, never prose
    /// alone": a thread must carry at least one condition (arcs
    /// `EmptyStakes` mirror).
    EmptyObjective,
    /// An `objective` entry is corrupt: not a valid id, not a `pred.*`
    /// id, unknown `kind` tag, missing keys, or wrong-typed values.
    BadObjective { raw: String },
    /// An objective `chronicle` condition's `(pass_id, step_seq)` PK
    /// pair is absent from the `chronicle` table.
    UnknownChronicleObjective { pass_id: String, step_seq: i64 },
    /// `giver` is not a valid id, or is not in a char/org domain.
    BadGiver { raw: String },
    /// `giver` passed grammar but names a dead char/org row. `id` is
    /// the thread id, `raw` the offending ref.
    UnknownGiver { id: String, raw: String },
    /// A participant entry is not a valid id, or is not in a
    /// participant domain (`char`/`org`; arcs gate precedent).
    BadParticipantRef { raw: String },
    /// A participant entry passed grammar but names a dead char/org
    /// row. `id` is the thread id, `raw` the offending ref.
    UnknownParticipantRef { id: String, raw: String },
    /// `clock_size` is below 1 — the authored clock must have at least
    /// one segment to fill (§5.2 L856-857). `value` is the authored
    /// number verbatim.
    BadClockSize { value: i64 },
    /// The deadline shape is corrupt or malformed: a `deadline_event`
    /// cell that is not a valid `event.*` id, or window columns present
    /// without the `scheduled_day` they qualify (read-side refusal).
    /// The typed [`crate::threads::ThreadDeadline`] makes this
    /// unrepresentable at the write boundary.
    BadDeadline,
    /// A `scheduled` deadline's window start is after its end
    /// (events `BadWindow` precedent).
    BadDeadlineWindow,
    /// Both deadline representations are present (`deadline_event` AND
    /// a scheduling column) — §5.2 permits data OR event link, never
    /// both. Read-side refusal: the typed enum makes the conflict
    /// unrepresentable at the write boundary.
    BadDeadlineConflict,
    /// A deadline day number is negative — day numbers never go below
    /// the epoch (§3.4; [`crate::calendar::Date::try_from_day_number`]).
    /// Read-side refusal: the typed `Date` is non-negative by
    /// construction.
    BadDeadlineDay,
    /// A `deadline_event` link names an event row absent from the
    /// `events` table. `id` is the thread id, `raw` the event ref.
    UnknownDeadlineEvent { id: String, raw: String },
    /// A write/update/retire/clock/status operation targeted a thread
    /// row that does not exist (named-unknown-row refusal).
    UnknownThread { id: String },
    /// A thread status transition is illegal (§5.2 closed lifecycle,
    /// T11 §2.1 — D1: thread mutator): ONLY Open threads may move to
    /// Complete/Failed/Abandoned — nothing leaves a terminal status.
    /// `id` is the thread, `from`/`to` the status tokens verbatim.
    IllegalTransition {
        id: String,
        from: String,
        to: String,
    },
    /// A `thread.progress` increment payload is malformed: not a JSON
    /// object, missing/wrong-typed keys, or a zero `segments` count
    /// (zero explains nothing; 0008-D4 fail-loud).
    BadProgressPayload { raw: String },
    /// A `thread.progress` increment's `thread` field does not parse as
    /// a `thread.*` id.
    BadProgressThread { raw: String },
    /// A chronicle record routed to the progress appender carries an
    /// rtype other than `thread.progress`.
    BadProgressRtype { raw: String },
    /// A stored `visibility` TEXT is not `gm`/`player` (corrupt-row
    /// refusal on read; [`crate::visibility::Visibility::parse`]).
    BadVisibility { raw: String },
    /// A stored `status` TEXT is not one of the four closed status
    /// tokens (corrupt-row refusal on read; strict parse where TEXT
    /// meets types — 0008-D2).
    InvalidStatus { raw: String },
}

impl fmt::Display for ThreadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::BadThreadId { raw } => {
                write!(f, "thread id `{raw}`: domain segment must be `thread`")
            }
            Self::EmptyObjective => write!(
                f,
                "thread objective must not be empty: objectives are machine-checkable, never prose alone"
            ),
            Self::BadObjective { raw } => write!(
                f,
                "invalid objective condition `{raw}`: expected \
                 {{\"kind\":\"pred\",\"id\":\"pred.*\"}} or \
                 {{\"kind\":\"chronicle\",\"pass_id\":string,\"step_seq\":integer}}"
            ),
            Self::UnknownChronicleObjective { pass_id, step_seq } => write!(
                f,
                "thread objective links unknown chronicle record `{pass_id}#{step_seq}`"
            ),
            Self::BadGiver { raw } => write!(
                f,
                "invalid thread giver `{raw}`: expected a `char` or `org` id"
            ),
            Self::UnknownGiver { id, raw } => {
                write!(f, "thread `{id}` has unknown giver `{raw}`")
            }
            Self::BadParticipantRef { raw } => write!(
                f,
                "invalid participant reference `{raw}`: expected a `char` or `org` id"
            ),
            Self::UnknownParticipantRef { id, raw } => {
                write!(f, "thread `{id}` references unknown participant `{raw}`")
            }
            Self::BadClockSize { value } => {
                write!(f, "thread clock size {value}: must be at least 1")
            }
            Self::BadDeadline => write!(
                f,
                "invalid thread deadline: expected an `event.*` link or a \
                 `scheduled_day` (window columns require it)"
            ),
            Self::BadDeadlineWindow => {
                write!(f, "thread deadline window start is after its end")
            }
            Self::BadDeadlineConflict => write!(
                f,
                "thread deadline conflict: an event link AND scheduling data are mutually exclusive"
            ),
            Self::BadDeadlineDay => write!(
                f,
                "thread deadline day is negative: day numbers never precede the epoch"
            ),
            Self::UnknownDeadlineEvent { id, raw } => {
                write!(f, "thread `{id}` links unknown deadline event `{raw}`")
            }
            Self::UnknownThread { id } => write!(f, "unknown thread `{id}`"),
            Self::IllegalTransition { id, from, to } => write!(
                f,
                "illegal thread status transition `{id}`: `{from}` -> `{to}` \
                 (only open threads may complete, fail, or abandon)"
            ),
            Self::BadProgressPayload { raw } => write!(
                f,
                "invalid thread-progress payload `{raw}`: expected \
                 {{\"thread\":\"thread.*\",\"segments\":nonzero-integer,\"evidence\":string}}"
            ),
            Self::BadProgressThread { raw } => write!(
                f,
                "thread-progress increment targets `{raw}`: expected a `thread.*` id"
            ),
            Self::BadProgressRtype { raw } => {
                write!(f, "chronicle record type `{raw}` is not `thread.progress`")
            }
            Self::BadVisibility { raw } => write!(
                f,
                "invalid thread visibility `{raw}`: expected `gm` or `player`"
            ),
            Self::InvalidStatus { raw } => write!(
                f,
                "invalid thread status `{raw}`: expected `open`/`complete`/`failed`/`abandoned`"
            ),
        }
    }
}

impl std::error::Error for ThreadError {}

impl From<StoreError> for ThreadError {
    fn from(e: StoreError) -> Self {
        ThreadError::Store(e)
    }
}

impl From<IdError> for ThreadError {
    fn from(e: IdError) -> Self {
        ThreadError::Id(e)
    }
}

impl From<TombstoneError> for ThreadError {
    fn from(e: TombstoneError) -> Self {
        match e {
            TombstoneError::Store(e) => ThreadError::Store(e),
            TombstoneError::Id(e) => ThreadError::Id(e),
        }
    }
}
