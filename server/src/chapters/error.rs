//! [`ChapterError`]: the named chapter-module failure modes (task
//! 0010-T10). Hand-rolled enum + Display + `std::error::Error` +
//! conversions (arcs/error.rs convention; minimal-deps house rule —
//! no thiserror). Every variant names the offending raw id verbatim
//! so callers (and tests) never string-match blindly.

use std::fmt;

use crate::compaction::CompactionError;
use crate::ids::IdError;
use crate::store::StoreError;

/// Why a chapter operation was refused — named reasons with
/// deterministic Display.
#[derive(Debug)]
pub enum ChapterError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including the duplicate-id guard's
    /// [`IdError::DuplicateId`], which names the clashing id (dups
    /// ride the shared id machinery — A3).
    Id(IdError),
    /// A chapter id text failed [`crate::ids::EntityId::parse`] or
    /// its domain segment is not `chapter` (create_arc `BadArcId`
    /// gate precedent; `chapter` is a registered built-in domain).
    BadChapterId { raw: String },
    /// A close/get targeted a chapter row that does not exist
    /// (named-unknown-row refusal — `UnknownArc` precedent; A4-iii).
    UnknownChapter { id: String },
    /// A close targeted an already-closed chapter (A4-i: "an arc
    /// should only ever have 1 closing"; `close_day` is already
    /// fixed).
    ChapterAlreadyClosed { id: String },
    /// An open was refused because another chapter is already open —
    /// AT MOST ONE chapter may be open at a time (A4-ii). `id` names
    /// the blocking open chapter.
    OpenChapterExists { id: String },
    /// A close day precedes the chapter's open day (A2: the range is
    /// `[open_day, close_day]` INCLUSIVE; `close_day >= open_day` is
    /// the named guard).
    InvalidChapterRange { from: i64, to: i64 },
    /// A range query targeted an OPEN chapter (A7: bounds are fixed
    /// only at close — T11 distills at close; pre-close inspection
    /// uses the raw query APIs). Raised by the range-query surface
    /// (`chapter_range`); declared with the module so the named set
    /// is pinned.
    ChapterStillOpen { id: String },
    /// The chapter-distill plan/stage step of the close pipeline
    /// (T11, A7/R3) refused — model failure, invalid window, or
    /// summaries-table failure. The pipeline's PRE-BARRIER failure
    /// channel: the staged txn aborts, nothing commits (R3).
    Distill(CompactionError),
}

impl fmt::Display for ChapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::BadChapterId { raw } => {
                write!(f, "chapter id `{raw}`: domain segment must be `chapter`")
            }
            Self::UnknownChapter { id } => write!(f, "unknown chapter `{id}`"),
            Self::ChapterAlreadyClosed { id } => {
                write!(f, "chapter `{id}` is already closed")
            }
            Self::OpenChapterExists { id } => write!(
                f,
                "chapter `{id}` is already open: at most one chapter may be open"
            ),
            Self::InvalidChapterRange { from, to } => write!(
                f,
                "invalid chapter range: close day {to} precedes open day {from}"
            ),
            Self::ChapterStillOpen { id } => write!(
                f,
                "chapter `{id}` is still open: its range is fixed only at close"
            ),
            Self::Distill(e) => write!(f, "chapter distill: {e}"),
        }
    }
}

impl std::error::Error for ChapterError {}

impl From<StoreError> for ChapterError {
    fn from(e: StoreError) -> Self {
        ChapterError::Store(e)
    }
}

impl From<IdError> for ChapterError {
    fn from(e: IdError) -> Self {
        ChapterError::Id(e)
    }
}

impl From<CompactionError> for ChapterError {
    fn from(e: CompactionError) -> Self {
        ChapterError::Distill(e)
    }
}
