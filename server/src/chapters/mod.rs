//! Chapters (task 0010-T10): the summary + context-management device —
//! free-function DAL over the `chapters` table.
//!
//! A chapter captures a day-bounded window `[open_day, close_day]`
//! (inclusive; caller-supplied i64 — no wall clock). AT MOST ONE
//! chapter is open at a time; status is DERIVED from `close_day IS
//! NULL` (no status column). Open/close each write the chapters row
//! AND one chronicle event (`chapter.open`/`chapter.close`, Authored,
//! Gm-visible, scope `chapter`) inside ONE transaction — abort on any
//! failure. The `chapter` id domain is a registered built-in (ids
//! registry); duplicates ride the shared id machinery.
//!
//! The range-query surface ([`dal::chapter_range`] — closed chapters
//! only; A7) returns the fixed `[open_day, close_day]` INCLUSIVE
//! window plus the chronicle records and event beats inside it — the
//! T11 distillation primitive. Open chapters refuse with the named
//! [`error::ChapterError::ChapterStillOpen`].
//!
//! [`seams`] (task 0010-T11 §2.2, A2) adds the PURE seam-detection
//! candidate fns over injected data (arc resolved / term-end /
//! completed-thread clusters — range-based association only, window
//! boundaries INCLUSIVE per chapter_range).
//!
//! [`close`] (task 0010-T11 §2.3, A7/R3) adds the caller-driven
//! close pipeline: guards → zero-write distill plan → ONE staged txn
//! (row + close event + tier-3 distillate) → checkpoint barrier →
//! idempotent save tag, with pre-barrier failure leaving the store
//! byte-invariant. The T10 [`dal::close_chapter`] keeps its
//! identical one-txn self-committing semantics.

pub mod close;
pub mod dal;
pub mod error;
pub mod seams;
pub mod suggest;
pub mod types;

pub use close::{CloseOutcome, close_chapter_pipeline, close_tag_slug, ensure_close_tag};
pub use dal::{chapter_range, close_chapter, ensure_tables, get_chapter, open_chapter};
pub use error::ChapterError;
pub use seams::{
    ArcSnapshot, DayWindow, SeamCandidate, SeamTrigger, THREAD_CLUSTER_MIN, ThreadSnapshot,
    arc_resolution, default_term_end_days, term_end_days, thread_clusters,
};
pub use suggest::{
    CloseSuggestionInput, CloseSuggestionReport, detect_close_suggestions,
    suggestion_approval_reason,
};
pub use types::{Chapter, ChapterRange};
