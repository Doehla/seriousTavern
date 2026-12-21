//! Stable namespaced entity IDs: grammar, registration, uniqueness, and
//! dangling-reference resolution (docs/game_system.md §1.2, §1.8).
//!
//! The §1.2 grammar (EntityId, IdError, MalformedReason, segment
//! validators) lives in the shared crate (task 0015-T0) and is re-exported
//! here — the public surface is unchanged. Registration-side logic
//! (registry, uniqueness, dangling) stays in this module: it layers
//! registration/apply-time checks on the shared grammar (parse-vs-validate
//! split preserved).

mod dangling;
mod registry;
mod uniqueness;

#[cfg(test)]
mod tests;

// Grammar surface: single-sourced in serious-tavern-shared (0015-T0).
pub use serious_tavern_shared::ids::{EntityId, IdError, MalformedReason};

// `is_slug_segment` stays crate-internal (used by the store's table-name
// validation); `is_word_segment` likewise (the store's scope layer validates
// kind names against it, task 0006-T3); everything else is part of the
// public §1.2 surface.
pub(crate) use serious_tavern_shared::ids::{is_slug_segment, is_word_segment};

pub use dangling::{
    DanglingEntry, DanglingReport, Identifiable, RefStatus, check_apply_refs, classify_ref,
    find_dangling,
};
pub use registry::{BUILTIN_DOMAINS, DomainRegistry};
pub use uniqueness::{IdIndex, index_ids};
