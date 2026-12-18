//! Narrative threads DAL surface — READ-ONLY port (0011-T2).
//!
//! The read slice of the server's `threads` module: row parsing, the
//! audience-filtered getters/listers, and the two DERIVED projections
//! (deadline status + progress clock). Write-side surface (create /
//! update / retire / gates / dangling report / the append boundary)
//! stays with the harness; this crate only ever reads.

mod dal;
mod error;
mod progress;
mod types;

pub use dal::{deadline_status, get_thread, list_threads};
pub use error::ThreadError;
pub use progress::thread_clock;
pub use types::{
    ClockSegment, ClockView, DeadlineStatus, ObjectiveCondition, ProgressIncrement, Thread,
    ThreadDeadline, ThreadStatus,
};
