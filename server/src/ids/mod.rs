//! Stable namespaced entity IDs: grammar, registration, uniqueness, and
//! dangling-reference resolution (docs/game_system.md §1.2, §1.8).
//!
//! Library-first module: pure in-memory logic, no I/O, no new dependencies.
//! Validation is a parse-vs-validate split — [`EntityId::parse`] checks the
//! grammar only (registration-independent), [`DomainRegistry::validate`]
//! layers the registration check on a parsed id.
//!
//! Split by concern: identity (grammar), errors, registry (domains),
//! uniqueness (IdIndex), dangling (classification + apply-time gate). The
//! public surface is unchanged: everything below is re-exported here exactly
//! as the former flat `ids.rs` exposed it.

mod dangling;
mod errors;
mod identity;
mod registry;
mod uniqueness;

#[cfg(test)]
mod tests;

// `is_slug_segment` stays crate-internal (used by the store's table-name
// validation); `is_word_segment` likewise (the store's scope layer validates
// kind names against it, task 0006-T3); everything else is part of the
// public §1.2 surface.
pub(crate) use identity::{is_slug_segment, is_word_segment};

pub use dangling::{
    DanglingEntry, DanglingReport, Identifiable, RefStatus, check_apply_refs, classify_ref,
    find_dangling,
};
pub use errors::{IdError, MalformedReason};
pub use identity::EntityId;
pub use registry::{BUILTIN_DOMAINS, DomainRegistry};
pub use uniqueness::{IdIndex, index_ids};
