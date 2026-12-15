//! Per-day checkpoint slug wrapper (§7.4: one `save.checkpoint.*` ref
//! per simulated in-game day).
//!
//! Thin on purpose: the existing ref API ([`crate::store::refs`]) holds
//! all logic — the sanitizer maps the pass id to a grammar-valid slug
//! deterministically, and [`crate::store::Store::ensure_checkpoint`]
//! resolves first, creates only if absent (replay-safe). This wrapper
//! binds the DAY and pins the contract; `store/` is untouched.
//!
//! Determinism proof: composition of two pure fns (no I/O, no clock) ⇒
//! same day ⇒ identical ref on replay — the §7.4 contract that slugs
//! are "derived deterministically from the pass id" and replays
//! reproduce the same refs.
//!
//! One ref per day: day ⇒ pass id is injective and the sanitizer maps
//! the family uniformly (`_` → `-`), so day ⇒ slug is injective within
//! the family (`sim_tick_d12` → `save.checkpoint.sim-tick-d12`).
//! Cross-namespace injectivity is not claimed; replay stability is the
//! operative guarantee.
//!
//! Known limit (deferred, OQ2): dolt tags are global across branches —
//! two stories simulating the same day share a ref. Story-scoped
//! pass-id composites are the known fix, needed only if cross-story
//! simulation lands.

use crate::simulation::{SimulationError, pass_id::tick_pass_id};
use crate::store::refs::RefName;

/// Deterministic checkpoint ref for one simulated day (§7.4).
///
/// # Errors
///
/// [`SimulationError::NegativeDay`] for `day < 0` — the day binding of
/// the pass-id builder refuses negative days.
pub fn day_checkpoint_ref(day: i64) -> Result<RefName, SimulationError> {
    Ok(RefName::checkpoint(&tick_pass_id(day)?))
}

/// Ref name for an existing simulation pass id (pure delegation to the
/// deterministic sanitizer — same ref [`day_checkpoint_ref`] derives).
pub fn checkpoint_ref_for_pass(pass_id: &str) -> RefName {
    RefName::checkpoint(pass_id)
}
