//! Bucketing (§6.4:1243-1249, D-4): classify recall candidates into
//! the three closed buckets — episodic (vec1 flat scan), fixed
//! knowledge (exact lore lookups + chronicle index), state (exact-ID
//! verbatim passthrough). PURE core + thin stage adapter (A2).

use crate::flow::{Effect, FlowError};
use crate::memory::{UnitKind, list_embeddings};

use super::error::RecallError;
use super::types::{BucketedCandidates, RecallContext, UnitRef};

/// PURE bucketing core (store reads only, no writes): explicit
/// assignments (`fixed_lore_ids`, `state_ids`) win over the episodic
/// flat scan; everything else with an embedding row is episodic. The
/// flat scan IS the spec's answer below ~512 hot-set vectors
/// (gs:1250-1251); `list_embeddings` order is deterministic
/// (`ORDER BY unit_id`, dal.rs:312).
pub fn plan_bucketing(ctx: &RecallContext<'_>) -> Result<BucketedCandidates, RecallError> {
    let fixed_lore: Vec<UnitRef> = ctx
        .fixed_lore_ids
        .iter()
        .map(|id| UnitRef {
            kind: UnitKind::Lore,
            id: id.clone(),
        })
        .collect();
    let explicit: Vec<UnitRef> = fixed_lore
        .iter()
        .cloned()
        .chain(ctx.state_ids.iter().cloned())
        .collect();
    let mut episodic = Vec::new();
    for kind in [UnitKind::Lore, UnitKind::Summary] {
        for unit in list_embeddings(ctx.store, kind)? {
            let reference = UnitRef {
                kind: unit.kind.clone(),
                id: unit.id,
            };
            if !explicit.contains(&reference) {
                episodic.push(reference);
            }
        }
    }
    Ok(BucketedCandidates {
        episodic,
        fixed_lore,
        state: ctx.state_ids.clone(),
    })
}

// --- the bucketing stage (thin adapter; A2) -----------------------------------

/// Stable stage name (failure reports name it, §9.1).
pub const BUCKETING_STAGE: &str = "bucketing";

/// Map a recall error into a named stage failure (§9.1); DAL errors
/// convert via the `From` impls.
fn fail(e: impl Into<RecallError>) -> FlowError {
    FlowError::StageFailed {
        step: BUCKETING_STAGE,
        message: e.into().to_string(),
    }
}

/// The `bucketing` stage: classify candidates into buckets, park the
/// inventory on the context for the retrieval stage (pure read +
/// scratch write; no store mutation).
pub fn bucketing_stage<'a>(
    ctx: &RecallContext<'a>,
) -> Result<(RecallContext<'a>, Vec<Effect>), FlowError> {
    let mut out = ctx.clone();
    out.bucketed = Some(plan_bucketing(ctx).map_err(fail)?);
    Ok((out, Vec::new()))
}
