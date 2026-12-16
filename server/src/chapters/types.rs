//! [`Chapter`] + [`ChapterRange`]: the chapter row type and the
//! closed-chapter range-query result (task 0010-T10).

use crate::chronicle::ChronicleRecord;
use crate::ids::EntityId;

/// One chapter (A3 minimal: id + day window — no kind enumeration,
/// no pack content). `close_day` `None` = the chapter is OPEN;
/// status is DERIVED from `close_day IS NULL` (no status column).
/// Days are caller-supplied i64 (A4-iv: no wall clock anywhere).
#[derive(Clone, PartialEq, Debug)]
pub struct Chapter {
    /// The chapter id (`chapter.*` domain — `chapter` is a
    /// registered built-in id domain).
    pub chapter_id: EntityId,
    /// The open boundary day (inclusive range start).
    pub open_day: i64,
    /// The close boundary day (inclusive range end); `None` = open.
    pub close_day: Option<i64>,
}

impl Chapter {
    /// True while the chapter is open (`close_day IS NULL` — the
    /// derived-status contract; there is no stored status).
    pub fn is_open(&self) -> bool {
        self.close_day.is_none()
    }
}

/// The closed-chapter range-query result (A7 — the T11 distillation
/// primitive): the fixed day window `[from, to]` INCLUSIVE plus
/// everything that falls inside it. Both boundary days are IN (pinned
/// by test). Produced by [`super::dal::chapter_range`] — valid for
/// CLOSED chapters only (open chapters refuse with
/// [`super::error::ChapterError::ChapterStillOpen`]).
#[derive(Clone, PartialEq, Debug)]
pub struct ChapterRange {
    /// The chapter the range belongs to.
    pub chapter_id: EntityId,
    /// Inclusive range start (= the chapter's `open_day`).
    pub from: i64,
    /// Inclusive range end (= the chapter's `close_day`).
    pub to: i64,
    /// Chronicle records whose `day` falls in `[from, to]`
    /// ([`crate::chronicle::RecordFilter::day_range`] — inclusive;
    /// recall order `(day, pass_id, step_seq)`). Includes the
    /// chapter's own lifecycle events (both boundary days are IN).
    pub records: Vec<ChronicleRecord>,
    /// Event ids whose `scheduled_date` falls in `[from, to]` (the
    /// store/event.rs BETWEEN pattern), ordered by
    /// `(scheduled_date, event_id)` for determinism.
    pub event_ids: Vec<EntityId>,
}
