//! Chronicle: the §1.5 event log — append-only record of what happened in
//! the simulation, one row per `(pass_id, step_seq)` step effect.
//!
//! # Model (design doc `docs/tasks/t4-design.md`)
//!
//! * [`ChronicleRecord`] carries the §1.5 fields; `id` is derived, never
//!   caller-supplied: `{pass_id}#{step_seq}` (OQ-1). The TEXT PK enforces
//!   pair uniqueness, which is what makes replay idempotent and determinism
//!   checkable.
//! * Appends ride the shipped effect surface: [`append_effect`] emits an
//!   [`crate::flow::Effect::StoreWrite`] (`{table, op, row}` — the shape the
//!   store executor already routes), so chronicle rows commit atomically
//!   with every other store write of the same pass (§9.2 stage-then-commit).
//!   [`append`] is the direct convenience for non-flow callers and tests.
//! * Recall queries go through the `(day, scope, type)` index (OQ-2);
//!   history/rebuild walks are served by the PK.
//! * No wall-clock anywhere (OQ-7): `day` is caller-supplied from the
//!   simulation calendar. Replay identity keys on content hashes, never
//!   DoltLite commit hashes (§4/§9.2).
//!
//! Single-writer: one [`crate::store::Store`] at a time, mirroring the
//! store contract.
//!
//! Split by struct/concern: provenance, record, error, filter, append,
//! query/history, rebuild. The public surface is unchanged: everything
//! below is re-exported here exactly as the former flat `chronicle.rs`
//! exposed it.

mod append;
mod error;
mod filter;
mod provenance;
mod query;
mod rebuild;
mod record;

#[cfg(test)]
mod tests;

// Visibility is cross-cutting (§1.6, T5 OQ-1): the shared module owns the
// type and chronicle re-exports it, so T4's API is unchanged. Strictness
// lives HERE — the shared `parse` is error-free (Option); every chronicle
// read path maps `None` to `InvalidVisibility` (OQ-6 unchanged).
pub use crate::visibility::Visibility;

pub use append::{append, append_effect};
pub use error::ChronicleError;
pub use filter::RecordFilter;
pub use provenance::{Provenance, provenance_to_text};
pub use query::{history, query};
pub use rebuild::{RebuildReport, divergent_range, rebuild};
pub use record::{ChronicleRecord, record_id};
