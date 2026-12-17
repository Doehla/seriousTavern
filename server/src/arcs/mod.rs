//! Narrative arcs (§5.1): free-function DAL over the `arcs` table.
//!
//! An arc bundles stakes, participants, linked events, and optional
//! scope/chapter seams into a single tracked narrative thread.
//! References are strict: stake/participant ids are domain- and
//! liveness-gated, linked events are a discriminated union
//! (`chronicle` PK pair or `event.*` id) gated against the live
//! events/chronicle tables, and `chapter_ref` is a grammar-only seam
//! (no existence gate — 0008-D6).
//!
//! Status is frozen at creation (D2); the T11 status mutator
//! ([`mutator`]) is the first writer — Proposed/Active →
//! Resolved/Abandoned as ONE txn + chronicle event (the §9
//! request/journal pipeline itself stays deferred). Retirement is a
//! hard delete plus a tombstone (same pattern as characters/orgs/edges/items).

pub mod dal;
pub mod error;
pub mod mutator;
pub mod types;

pub use dal::{
    create_arc, dangling_report, ensure_tables, get_arc, list_arcs, retire_arc, update_arc,
};
pub use error::ArcError;
pub use mutator::{apply_arc_status, validate_arc_status};
pub use types::{Arc, ArcStatus, LinkedEventRef};
