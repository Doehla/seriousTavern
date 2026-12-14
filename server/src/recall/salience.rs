//! Salience scoring (§6.4:1237-1240, D-3): hard-coded named constants
//! (config later, D5), a PURE scoring core, and the thin stage adapter
//! that persists via `set_salience` (direct `&Store` write in the
//! caller's staged txn — A2).

use crate::flow::{Effect, FlowError};
use crate::memory::{UnitKind, get_salience, list_embeddings, list_summaries, set_salience};
use crate::store::Store;

use super::error::RecallError;
use super::types::RecallContext;

// --- constants (D-3/D5: hard-coded named; config later) ----------------------

/// Base score every unit starts from (clamped formula floor).
pub const SALIENCE_BASE: f64 = 0.5;
/// Recency decay per in-game day of age (pass-injected day, never
/// wall clock — D4).
pub const RECENCY_DECAY_PER_DAY: f64 = 0.02;
/// Canon/protected-list boost (§7.1) — DEFERRED seam (canon_ids).
pub const CANON_BOOST: f64 = 0.25;
/// Relationship-strength bonus (§4.2) — DEFERRED seam.
pub const RELATIONSHIP_BONUS: f64 = 0.15;
/// Player-attention boost — DEFERRED seam (attention_ids).
pub const PLAYER_ATTENTION_BOOST: f64 = 0.2;
/// Salient-anchor gate: `list_salience_at_least` threshold (D-6 hot
/// window clause c).
pub const SALIENT_ANCHOR_THRESHOLD: f64 = 0.7;

/// Resolved per-unit salience factors (D-3). Additive neutral
/// convention (A4): absent factors contribute 0.0 — they can never
/// shift a score. [`Default`] = fully neutral.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SalienceFactors {
    /// Tracker topic weight (DEFERRED; keyed by unit id until T4 wires).
    pub topic_weight: f64,
    /// Canon/protected boost (0.0 or [`CANON_BOOST`]).
    pub canon_boost: f64,
    /// Relationship-strength bonus (0.0 or [`RELATIONSHIP_BONUS`]).
    pub relationship_bonus: f64,
    /// Player-attention boost (0.0 or [`PLAYER_ATTENTION_BOOST`]).
    pub attention_boost: f64,
}

/// PURE salience core (store-free): the D-3 formula, clamped [0,1].
///
/// `score = SALIENCE_BASE − RECENCY_DECAY_PER_DAY × (current_day −
/// unit_day) + Σ applicable boosts`. Recompute = this same fn ⇒ AC5
/// "stored + recomputable" (pinned by test 5). `unit_day` is the
/// unit's in-game day (summary tier day; lore = `current_day`, no
/// decay — fixed knowledge is evergreen). Negative age (future-dated
/// unit) is allowed; the clamp bounds the result.
pub fn score_salience(current_day: i64, unit_day: i64, factors: &SalienceFactors) -> f64 {
    let age_days = (current_day - unit_day) as f64;
    let recency = RECENCY_DECAY_PER_DAY * age_days;
    (SALIENCE_BASE - recency
        + factors.topic_weight
        + factors.canon_boost
        + factors.relationship_bonus
        + factors.attention_boost)
        .clamp(0.0, 1.0)
}

/// PURE seam resolution (D-3): context seams → per-unit factors.
/// Empty seams ⇒ neutral 0.0 (A4); ids matching `unit_id` earn the
/// named boost.
pub fn resolve_salience_factors(unit_id: &str, ctx: &RecallContext<'_>) -> SalienceFactors {
    SalienceFactors {
        topic_weight: ctx.topic_weights.get(unit_id).copied().unwrap_or(0.0),
        canon_boost: if ctx.canon_ids.iter().any(|id| id == unit_id) {
            CANON_BOOST
        } else {
            0.0
        },
        relationship_bonus: ctx.relationship_bonus.get(unit_id).copied().unwrap_or(0.0),
        attention_boost: if ctx.attention_ids.iter().any(|id| id == unit_id) {
            PLAYER_ATTENTION_BOOST
        } else {
            0.0
        },
    }
}

/// PURE-ish salience recompute over a bare store (AC5: recompute = the
/// same pure fn): summary day from the summaries table, lore evergreen
/// at `current_day`, NEUTRAL factors (A4 — backfill/scheduled passes
/// carry no scene context; the recall pass injects seams via
/// [`recompute_salience`]).
pub fn salience_for(
    store: &Store,
    kind: UnitKind,
    id: &str,
    current_day: i64,
) -> Result<f64, RecallError> {
    let mut unit_day = current_day;
    if kind == UnitKind::Summary {
        for record in list_summaries(store, None, None)? {
            if record.summary_id == id {
                unit_day = record.day;
                break;
            }
        }
    }
    Ok(score_salience(
        current_day,
        unit_day,
        &SalienceFactors::default(),
    ))
}

/// Recompute one unit's salience (AC5: recompute = the same pure fn),
/// with the pass context's deferred-salience seams (D-3; empty ⇒
/// neutral 0.0, A4).
pub fn recompute_salience(
    ctx: &RecallContext<'_>,
    kind: UnitKind,
    id: &str,
) -> Result<f64, RecallError> {
    let mut unit_day = ctx.day;
    if kind == UnitKind::Summary {
        for record in list_summaries(ctx.store, None, None)? {
            if record.summary_id == id {
                unit_day = record.day;
                break;
            }
        }
    }
    Ok(score_salience(
        ctx.day,
        unit_day,
        &resolve_salience_factors(id, ctx),
    ))
}

// --- the salience stage (thin adapter over the pure core; A2) ----------------

/// Stable stage name (failure reports name it, §9.1).
pub const SALIENCE_STAGE: &str = "salience";

/// Map a recall error into a named stage failure (§9.1); DAL errors
/// convert via the `From` impls.
fn fail(e: impl Into<RecallError>) -> FlowError {
    FlowError::StageFailed {
        step: SALIENCE_STAGE,
        message: e.into().to_string(),
    }
}

/// The `salience` stage: recompute + persist salience for every
/// embedded unit (direct `&Store` writes via `set_salience` in the
/// caller's staged txn — A2; no `Effect::StoreWrite` bridge).
pub fn salience_stage<'a>(
    ctx: &RecallContext<'a>,
) -> Result<(RecallContext<'a>, Vec<Effect>), FlowError> {
    let mut out = ctx.clone();
    for kind in [UnitKind::Lore, UnitKind::Summary] {
        for unit in list_embeddings(ctx.store, kind.clone()).map_err(fail)? {
            let score = recompute_salience(ctx, kind.clone(), &unit.id).map_err(fail)?;
            set_salience(ctx.store, kind.clone(), &unit.id, score, ctx.day).map_err(fail)?;
        }
    }
    out.ranked.clear();
    Ok((out, Vec::new()))
}

/// Read a stored salience score (no row yet ⇒ neutral 0.0).
pub fn stored_salience(
    ctx: &RecallContext<'_>,
    kind: UnitKind,
    id: &str,
) -> Result<f64, RecallError> {
    Ok(get_salience(ctx.store, kind, id)?
        .map(|row| row.score)
        .unwrap_or(0.0))
}
