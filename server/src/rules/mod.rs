//! Rule repository (§3.2): versioned baseline rule modules, rule entries,
//! and the two-pass dangling-ID policy (§1.2) applied to rule references.
//!
//! # Layout decision (2026-12-12)
//!
//! State access lives IN this module: `rules/` owns ALL rule DDL + SQL +
//! ref resolution (its own DAL over [`Store`], tombstone.rs style) — there
//! is no separate DAL type in `crate::store`. The tables live in the same
//! DoltLite store as everything else; the module wraps them behind its
//! handle surface (free functions taking `&Store`). The store only knows
//! the module for lifecycle wiring ([`crate::store::db`] calls
//! [`ensure_tables`] on create/open via the `StoreError::Rules`
//! conversion).
//!
//! # Model (§3.2)
//!
//! * **Rule modules** (`rule.module.<slug>`) group rules under a named set
//!   (combat, exploration, …). Every rule record references its module by
//!   stable ID — membership is a referencing field, never positional
//!   order (§1.2).
//! * **Rule entries** (`rule.check.*` / `rule.tracker.*` /
//!   `rule.procedure.*`) declare rule content: checks, hard-stat trackers,
//!   resolution procedures. The entry's kind is derived from its id's kind
//!   segment (mismatch = named error).
//! * **References are stable `rule.*` ids**, gated twice (§1.2): apply-time
//!   rejection ([`check_apply_refs`]) and a load-time [`dangling_report`]
//!   (two-pass: load all → resolve refs → report unresolved, retired ≠
//!   missing via [`crate::tombstone`]), never fatal, never silent.
//! * **Provenance**: baseline vs campaign-authored content stays
//!   distinguishable (§3.2); baseline materialization lands with T8/T9.

mod dal;
mod error;
mod types;

#[cfg(test)]
mod tests;

pub use dal::{
    create_entry, create_module, dangling_report, ensure_tables, get_entry, get_module,
    list_entries_by_kind, list_entries_by_module,
};
pub use error::RulesError;
pub use types::{Provenance, RuleEntry, RuleKind, RuleModule};
