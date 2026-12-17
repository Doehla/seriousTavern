//! §6.5 compaction/tier machinery (0009-T6): the tier-transition
//! family — triggers (compression-check hook), 0→1/1→2/2→3 transitions,
//! supersede-never-delete tier rows, and the soul request→validate→
//! apply flow (§8; D-5). Mirrors the recall/ layering (t6-brief D-1):
//! PURE cores (store-free plain fns) + caller-driven async drivers
//! (A5 — no scheduler, no background tasks; the caller invokes them at
//! turn end / scene-arc boundary / distillation cadence).
//!
//! recall/ is one-way: this module consumes recall's frozen
//! [`CompressionRequest`]/`CompressionCheck` contract (A1) and fills
//! T5's noop hook with [`compression_check_tiers`] — callers swap it
//! in at pass assembly (`ctx.compression_check = compression_check_tiers`).

mod chapter_distill;
mod check;
mod error;
mod transitions;
mod types;

pub use chapter_distill::{
    CHAPTER_DISTILL_KIND, ChapterDistillPlan, chapter_material, plan_chapter_distill,
    stage_chapter_distill,
};
pub use check::{
    ARC_TOPIC_WEIGHT_THRESHOLD, DISTILL_VOLUME_THRESHOLD, compression_check_tiers,
    derive_watermark, uncaptured_tier1,
};
pub use error::CompactionError;
pub use transitions::{
    apply_soul_update, compact_scene_arc, content_hash_of, distill_scope, promote_turn_summary,
    summary_id_for, tier2_source_ids, valid_summary_id,
};
pub use types::{CompactionContext, CompactionReport};
