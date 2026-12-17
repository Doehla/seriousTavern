//! Narrative threads (§5.2): free-function DAL over the `threads`
//! table.
//!
//! A thread bundles a machine-checkable objective (discriminated
//! `pred` / `chronicle` conditions), a single giver, participants, an
//! authored progress clock, and a §3.6 deadline (scheduled data OR an
//! `event.*` link — never both) into one tracked narrative unit.
//! References are strict: giver/participant ids are domain- and
//! liveness-gated, objective chronicle pairs are PK-gated at write,
//! and `pred` objective refs are grammar-only until T8/T9 (tension T1).
//!
//! The progress clock is DERIVED, never stored (0008-D3): `filled`
//! sums `thread.progress` chronicle increments through
//! [`progress::thread_clock`]; [`progress::append_thread_progress`]
//! gates and delegates appends to the chronicle. The append path relies
//! on the chronicle's relaxed rtype grammar (0008-T2-R1: one optional
//! dot, admitting §5.2 L857-858's registered `thread.progress` type).
//! Deadline status is
//! derived against an INJECTED current day (tension T5/AC7 — no wall
//! clock in T2).
//!
//! Status and `clock_size` are FROZEN at creation (0008-D1/D2); the
//! T11 status mutator ([`mutator`]) is the first writer — Open →
//! Complete/Failed/Abandoned as ONE txn + chronicle event (the §9
//! W-tool request/journal pipeline itself stays deferred, so the
//! typed columns plus the closed [`ThreadStatus`] enum remain the
//! seam — note this whenever the freeze is revisited). Retirement is
//! a hard delete plus a tombstone (same pattern as characters/orgs/arcs).

pub mod dal;
pub mod error;
pub mod mutator;
pub mod progress;
pub mod types;

pub use dal::{
    create_thread, dangling_report, deadline_status, ensure_tables, get_thread, list_threads,
    retire_thread, update_thread,
};
pub use error::ThreadError;
pub use mutator::{apply_thread_status, validate_thread_status};
pub use progress::{append_thread_progress, thread_clock};
pub use types::{
    ClockSegment, ClockView, DeadlineStatus, ObjectiveCondition, ProgressIncrement, Thread,
    ThreadDeadline, ThreadStatus,
};
