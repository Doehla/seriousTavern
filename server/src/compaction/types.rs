//! §6.5 compaction types (0009-T6 D-1): the driver-owned pass-injected
//! context (A3 ruling: watermark fields ride the context — no watermark
//! table, no persistence inside T6) and the transition report.
//! [`crate::recall::CompressionRequest`] / `CompressionCheck` live in
//! recall/types.rs (T5 shipped them; A1 ruling — T6 fills, never redefines).

use std::collections::BTreeMap;

use crate::store::Store;

/// Everything one compaction driver run knows (A5: caller-driven — no
/// scheduler, no background tasks; the caller assembles this and invokes
/// the pub fns). All time is pass-injected (D4: no wall clock anywhere).
pub struct CompactionContext<'a> {
    /// The campaign store (tier rows + souls; writes ride the caller's
    /// staged txn — recall A2 precedent).
    pub store: &'a Store,
    /// Pass id this compaction runs under (§1.2 grammar; caller-owned).
    /// Summary ids derive `{pass_id}#{step_seq}` (D-4).
    pub pass_id: String,
    /// In-game day the transition runs on — pass-injected, NEVER wall
    /// clock (D4). Written verbatim into every row this run commits.
    pub day: i64,
    /// Current scene scope (§3.3) — the anchor the 1→2 digests hang
    /// under when the caller sets one; `None` ⇒ unanchored.
    pub current_scope: Option<String>,
    /// Tracker topic weights keyed by topic (T4 seam, RecallContext
    /// mirror): may bias arc-boundary detection; empty ⇒ neutral.
    pub topic_weights: BTreeMap<String, f64>,
    /// Driver-owned compaction watermark (A3): the day the last 1→2/2→3
    /// transition committed (`None` ⇒ never compacted). The driver
    /// advances it in place after a committing run; the caller may also
    /// seed it. Derivable view: [`derive_watermark`] over tier 2/3 rows.
    pub watermark_day: Option<i64>,
    /// Driver-owned summary-id allocator: the next `{pass_id}#{step_seq}`
    /// step_seq to hand out (D-4 caller-derived ids; the driver advances
    /// it per row committed this run).
    pub next_step_seq: usize,
}

impl<'a> CompactionContext<'a> {
    /// Fresh context: empty seams, no watermark, step allocator at 0.
    pub fn new(store: &'a Store, pass_id: &str, day: i64) -> Self {
        Self {
            store,
            pass_id: pass_id.to_string(),
            day,
            current_scope: None,
            topic_weights: BTreeMap::new(),
            watermark_day: None,
            next_step_seq: 0,
        }
    }
}

/// What one driver run did (D-4 idempotency: `skipped` counts rows whose
/// recomputed content_hash matched the stored row — re-running compaction
/// over unchanged material is a no-op).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct CompactionReport {
    /// Tier-1 rows written (0→1 promotion).
    pub promoted: usize,
    /// Tier-2 rows written (1→2 scene/arc digests).
    pub digested: usize,
    /// Tier-3 rows written (2→3 distilled snapshots).
    pub distilled: usize,
    /// Rows skipped by the content_hash idempotency gate (D-4).
    pub skipped: usize,
    /// The watermark after the run (`None` ⇒ still never compacted).
    pub watermark_after: Option<i64>,
    /// Soul rows upserted (§8 request→validate→apply; D-5 gate passed).
    pub souls_updated: usize,
}
