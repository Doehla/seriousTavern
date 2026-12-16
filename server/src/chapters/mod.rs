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

pub mod dal;
pub mod error;
pub mod types;

pub use dal::{chapter_range, close_chapter, ensure_tables, get_chapter, open_chapter};
pub use error::ChapterError;
pub use types::{Chapter, ChapterRange};
