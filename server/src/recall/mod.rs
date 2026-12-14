//! Recall pipeline (§6.4): the retrieval path for episodic history and
//! fixed knowledge — salience scoring → bucketing → compression check
//! → scene-aware retrieval → ranked recall items (game_system.md:1227-
//! 1231). Two layers per D-2: PURE cores (store-free plain fns) +
//! thin StageFn adapters doing DIRECT `&Store` writes in the caller's
//! staged txn (A2). Stage order is FIXED; `step_seq` = index in
//! [`recall_pass`] stages.

mod buckets;
mod embed_write;
mod error;
mod retrieval;
mod salience;
mod types;

pub use buckets::{BUCKETING_STAGE, bucketing_stage, plan_bucketing};
pub use embed_write::{EmbedJob, EmbedUnit, backfill, plan_embedding_writes, run_embedding_writes};
pub use error::RecallError;
pub use retrieval::{
    RANK_STAGE, RECENT_DAY_WINDOW, RETRIEVAL_STAGE, SCENE_BIAS_CURRENT, SCENE_BIAS_NEIGHBOR,
    hot_window_filter, rank, rank_stage, retrieval_stage, scene_bias,
};
pub use salience::{
    CANON_BOOST, PLAYER_ATTENTION_BOOST, RECENCY_DECAY_PER_DAY, RELATIONSHIP_BONUS, SALIENCE_BASE,
    SALIENCE_STAGE, SALIENT_ANCHOR_THRESHOLD, SalienceFactors, recompute_salience, salience_for,
    salience_stage, score_salience, stored_salience,
};
pub use types::{
    BackfillReport, Bucket, BucketedCandidates, CompressionCheck, CompressionRequest, RankedItem,
    RecallContext, UnitRef,
};

use crate::flow::{Effect, FlowError, Pass, Stage};

/// Stable stage name for the compression check (D-5; failure reports
/// name it, §9.1).
pub const COMPRESSION_CHECK_STAGE: &str = "compression_check";

/// The compression-check hook's T5 default (D-5/A3): noop → `Ok(None)`.
/// T6 swaps in the real tier-transition check at pass assembly (one-way
/// dep compaction → recall). Pure fn pointer — no captures.
pub fn compression_check_noop(
    _ctx: &RecallContext<'_>,
) -> Result<Option<CompressionRequest>, RecallError> {
    Ok(None)
}

/// The `compression_check` stage adapter (D-5): runs the context's hook
/// and parks the result on the context for later stages. T5's noop
/// always parks `None`; T6 consumes it.
pub fn compression_check_stage<'a>(
    ctx: &RecallContext<'a>,
) -> Result<(RecallContext<'a>, Vec<Effect>), FlowError> {
    let mut out = ctx.clone();
    out.compression_request = (ctx.compression_check)(ctx).map_err(|e| FlowError::StageFailed {
        step: COMPRESSION_CHECK_STAGE,
        message: e.to_string(),
    })?;
    Ok((out, Vec::new()))
}

/// Assemble the recall pass (D-2): stage order FIXED — salience →
/// bucketing → compression check → scene-aware retrieval → rank
/// (game_system.md:1227-1231); `step_seq` = index in this vector. The
/// caller runs it via [`crate::flow::run`] (or the stage fns directly)
/// with a [`RecallContext`] built against their staged store.
pub fn recall_pass<'a>() -> Pass<RecallContext<'a>> {
    Pass {
        name: "recall",
        stages: vec![
            Stage {
                name: salience::SALIENCE_STAGE,
                run: salience::salience_stage,
            },
            Stage {
                name: buckets::BUCKETING_STAGE,
                run: buckets::bucketing_stage,
            },
            Stage {
                name: COMPRESSION_CHECK_STAGE,
                run: compression_check_stage,
            },
            Stage {
                name: retrieval::RETRIEVAL_STAGE,
                run: retrieval::retrieval_stage,
            },
            Stage {
                name: retrieval::RANK_STAGE,
                run: retrieval::rank_stage,
            },
        ],
    }
}
