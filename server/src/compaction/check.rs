//! The compression-check hook's real implementation (D-2): T5 ships the
//! [`CompressionCheck`] slot + noop; T6 fills it with [`compression_check_tiers`],
//! the tier-transition trigger check (§6.5:1281-83 VERBATIM: "Tier
//! promotion (0→1 at turn end, §6.1; 1→2 at scene/arc boundaries or the
//! day-rollover tick, §7.1; 2→3 as a scheduled distillation pass)").
//!
//! The check is PURE over the recall context (no captures — bare fn
//! pointer, StageFn constraint): every input rides [`RecallContext`]
//! pass-injected fields (day, current_scope, topic_weights — no wall
//! clock, D4) plus a single store scan via `list_summaries` (the T6
//! tier-transition scan surface, dal.rs:501-504). The compaction
//! watermark is DERIVED from durable tier state (max `day` over tier
//! 2/3 rows) — no watermark table, no new persistence (A3); it agrees
//! with the driver-owned [`CompactionContext::watermark_day`] by
//! construction, because every committed transition writes a row at
//! `ctx.day`.
//!
//! Triggers (named constants, D5 precedent 0009:68 — first pass, config
//! later):
//! * 2→3 fires when the tier-2 volume reaches [`DISTILL_VOLUME_THRESHOLD`]
//!   (scheduled distillation; the caller may also drive 2→3 directly via
//!   [`distill_scope`](super::transitions::distill_scope) — A5 caller-driven,
//!   no scheduler in repo). Checked FIRST: distillation runs on its own
//!   volume cadence and one pass carries one request.
//! * 1→2 fires when uncaptured tier-1 rows exist (not yet cited by any
//!   tier 2/3 row's `source_ids`) AND either trigger holds:
//!   - **scene boundary**: the pass-injected `current_scope` differs from
//!     an uncaptured tier-1 row's scope (the scene moved on since those
//!     summaries were written); or
//!   - **arc boundary**: `topic_weights` non-empty with a weight at or
//!     above [`ARC_TOPIC_WEIGHT_THRESHOLD`] (T4 seam; empty ⇒ neutral); or
//!   - **day-rollover tick**: a watermark exists and the pass-injected
//!     day is past it (never compacted ⇒ no rollover reference point ⇒
//!     waits for a scene/arc boundary).
//!
//! Otherwise `Ok(None)` — neutral context, zero requests.

use std::collections::HashSet;

use crate::memory::{SummaryRecord, list_summaries};
use crate::recall::{CompressionRequest, RecallContext, RecallError};
use crate::store::Store;

/// Arc-boundary signal threshold (D5 precedent 0009:68: hard-coded named
/// constant first pass, config later): a tracker topic weight at or above
/// this value marks the arc as digest-worthy (§6.5:1281-83). `topic_weights`
/// empty ⇒ neutral (t5-brief:35-36 seam).
pub const ARC_TOPIC_WEIGHT_THRESHOLD: f64 = 0.8;

/// 2→3 distillation volume threshold (§6.5:1266-67 "volume/day
/// thresholds"): once this many tier-2 rows exist, a distillation pass is
/// due. The caller-driven alternative (A5) is invoking
/// [`distill_scope`](super::transitions::distill_scope) directly.
pub const DISTILL_VOLUME_THRESHOLD: i64 = 4;

/// The tier scan shared by the check and the drivers: every summary row,
/// deterministic order (summary_id asc — `list_summaries` contract).
fn scan_tiers(store: &Store) -> Result<Vec<SummaryRecord>, RecallError> {
    list_summaries(store, None, None).map_err(RecallError::Memory)
}

/// The compaction watermark derived from durable tier state: the max
/// `day` over tier 2/3 rows (`None` ⇒ never compacted). The 1→2/2→3
/// transitions commit rows at the pass-injected day, so this view tracks
/// the driver-owned watermark (A3: no watermark table).
pub fn derive_watermark(rows: &[SummaryRecord]) -> Option<i64> {
    rows.iter().filter(|r| r.tier >= 2).map(|r| r.day).max()
}

/// The tier-1 rows no tier 2/3 row has consumed yet (its `source_ids`
/// cite none of their ids) — the 1→2 material set. Supersede-never-delete
/// (§6.5:1287-90): consumed tier-1 rows SURVIVE (drill-down to tier 0),
/// they are merely no longer pending.
pub fn uncaptured_tier1(rows: &[SummaryRecord]) -> Vec<SummaryRecord> {
    let captured: HashSet<&str> = rows
        .iter()
        .filter(|r| r.tier >= 2)
        .flat_map(|r| r.source_ids.iter().map(String::as_str))
        .collect();
    rows.iter()
        .filter(|r| r.tier == 1 && !captured.contains(r.summary_id.as_str()))
        .cloned()
        .collect()
}

/// The real compression check (D-2): exactly T5's [`CompressionCheck`]
/// fn-pointer type — plain fn item, no captures; callers swap it in by
/// assigning `ctx.compression_check = compression_check_tiers` at pass
/// assembly. Pure over the context + one store scan; fires 2→3 on the
/// volume threshold, else 1→2 on scene/arc boundary or day-rollover
/// (§6.5:1281-83), else `Ok(None)`.
pub fn compression_check_tiers(
    ctx: &RecallContext<'_>,
) -> Result<Option<CompressionRequest>, RecallError> {
    let rows = scan_tiers(ctx.store)?;

    // --- 2→3: scheduled distillation due by volume (checked first —
    // distillation runs on its own cadence; one pass carries one req). --
    let tier2: Vec<&SummaryRecord> = rows.iter().filter(|r| r.tier == 2).collect();
    if tier2.len() as i64 >= DISTILL_VOLUME_THRESHOLD {
        let mut source_ids: Vec<String> = tier2.iter().map(|r| r.summary_id.clone()).collect();
        source_ids.sort();
        source_ids.dedup();
        return Ok(Some(CompressionRequest {
            target_tier: 3,
            scope: None,
            source_ids,
            day: ctx.day,
        }));
    }

    // --- 1→2: scene/arc boundary or day-rollover tick, over uncaptured
    // tier-1 material (none pending ⇒ nothing to compact). ---------------
    let pending = uncaptured_tier1(&rows);
    if pending.is_empty() {
        return Ok(None);
    }
    let scene_boundary = match ctx.current_scope.as_deref() {
        Some(scope) => pending
            .iter()
            .any(|r| r.scope.as_deref().is_some_and(|s| s != scope)),
        None => false,
    };
    let arc_boundary = !ctx.topic_weights.is_empty()
        && ctx
            .topic_weights
            .values()
            .any(|w| *w >= ARC_TOPIC_WEIGHT_THRESHOLD);
    let day_rollover = match derive_watermark(&rows) {
        Some(watermark) => ctx.day > watermark,
        None => false, // never compacted ⇒ no rollover reference point
    };
    if !(scene_boundary || arc_boundary || day_rollover) {
        return Ok(None);
    }

    // One request per pass: the uncaptured tier-1 ids (deterministic
    // order — `list_summaries` yields summary_id asc and the filter
    // preserves it), anchored at the pass-injected current scope (the
    // driver re-derives its material set from the store — the request is
    // the signal, A5 caller-driven).
    let source_ids: Vec<String> = pending.iter().map(|r| r.summary_id.clone()).collect();
    Ok(Some(CompressionRequest {
        target_tier: 2,
        scope: ctx.current_scope.clone(),
        source_ids,
        day: ctx.day,
    }))
}
