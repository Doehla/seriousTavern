//! Day-scoped pass-id builder/parser for simulation tick passes
//! (§7.4: one pass id per simulated in-game day).
//!
//! # Scheme (§3 of the T1 design brief)
//!
//! Format: `sim_tick_d<day>` — the literal prefix `sim_tick_d` + the
//! decimal day, no zero padding, no hyphens. Examples: `sim_tick_d0`
//! (day 0), `sim_tick_d12` (day 12), `sim_tick_d365` (day 365).
//!
//! * **Grammar fit:** the suffix keeps the id inside the §1.2
//!   word-segment grammar `^[a-z][a-z0-9_]*$` (flow/journal.rs; pub
//!   mirror pipeline::valid_pass_id), so the id can name a journal
//!   sidecar `<pass_id>.jsonl` (filename safety).
//! * **Tick vs turn:** `sim_` is the simulation namespace; turn passes
//!   are live-played by the per-turn pipeline and never carry it. Pass
//!   identity keys on `(pass_id, step_seq)`, so cross-family collisions
//!   are structurally impossible.
//! * **Determinism:** pure fns of `day` — no clock (the journal
//!   injects its clock; this module never reads one).
//! * **Injectivity:** distinct days ⇒ distinct ids (decimal encoding,
//!   canonical form only — no leading zeros except day 0 itself), so
//!   replays reproduce the same ids and resolve the same refs.

use crate::simulation::SimulationError;

/// Literal prefix of the tick pass-id family (`sim_tick_d<day>`).
const TICK_PREFIX: &str = "sim_tick_d";

/// Day-scoped pass id for the tick pass simulating `day` (§7.4: one id
/// per simulated in-game day).
///
/// # Errors
///
/// [`SimulationError::NegativeDay`] for `day < 0` — pass ids cannot
/// encode negative days (§3.4 day numbers never go negative).
pub fn tick_pass_id(day: i64) -> Result<String, SimulationError> {
    if day < 0 {
        return Err(SimulationError::NegativeDay { day });
    }
    Ok(format!("{TICK_PREFIX}{day}"))
}

/// Parse a tick pass id, recovering the simulated day.
///
/// Accepts only the canonical builder form: the [`TICK_PREFIX`] prefix
/// followed by a non-empty run of ASCII digits with no leading zero
/// (except the single-char day `0`) — the exact inverse of
/// [`tick_pass_id`], so the family stays injective and padded or
/// malformed variants are refused, not normalized.
///
/// # Errors
///
/// [`SimulationError::BadPassId`] when `raw` is not a canonical tick
/// pass id (wrong/missing prefix, non-digit or padded suffix, i64
/// overflow).
pub fn parse_tick_pass_id(raw: &str) -> Result<i64, SimulationError> {
    let bad = || SimulationError::BadPassId {
        raw: raw.to_string(),
    };
    let suffix = raw.strip_prefix(TICK_PREFIX).ok_or_else(bad)?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    // Canonical form only: no zero padding (day 0 is the bare "0").
    if suffix.len() > 1 && suffix.starts_with('0') {
        return Err(bad());
    }
    suffix.parse::<i64>().map_err(|_| bad())
}
