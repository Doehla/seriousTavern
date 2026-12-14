//! Recall pipeline types (§6.4, 0009-T5 D-1): the pass context, the
//! ranked-output vocabulary, and the compression-check hook contract
//! (A3 ruling: T5 DEFINES [`CompressionRequest`] + [`CompressionCheck`];
//! T6 fills them — one-way dep compaction → recall).

use std::collections::BTreeMap;

use crate::memory::UnitKind;
use crate::store::Store;

use super::error::RecallError;

/// Closed bucket discriminator (§6.4:1243-1249): candidates are
/// bucketed by source and retrieved per bucket.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum Bucket {
    /// Episodic history — vec1 similarity over `unit_embeddings`.
    Episodic,
    /// Fixed knowledge — lore exact lookups + chronicle `(day, scope,
    /// type)` index queries.
    FixedKnowledge,
    /// Authoritative-state pointers — exact-ID verbatim passthrough,
    /// never fuzzy-retrieved (gs:1036-1038).
    State,
}

/// One retrievable unit reference: `(kind, id)` within a memory table
/// (the [`UnitKind`] closed vocabulary — `chat` stays closed, A5).
/// NOTE: no `Ord`/`Hash` derives — `UnitKind` carries neither; the
/// ranking total order (score desc, tie-break `(kind, id)` asc) goes
/// through [`retrieval::rank`](super::retrieval::rank).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct UnitRef {
    /// Which memory table the unit lives in.
    pub kind: UnitKind,
    /// The unit id within that kind (lore id, summary id, …).
    pub id: String,
}

/// One ranked recall item (§6.4 output → context assembly §6.6).
/// Deterministic total order: score desc, tie-break `(kind, id)` asc
/// (t5-brief D-6).
#[derive(Clone, PartialEq, Debug)]
pub struct RankedItem {
    /// The recalled unit.
    pub unit: UnitRef,
    /// Which bucket produced this item.
    pub bucket: Bucket,
    /// Retrieval score (cosine / stored salience + scene bias).
    pub score: f64,
    /// Provenance ids: lore id; summary `source_ids` via
    /// `summary_sources`; chronicle records as `{pass_id}#{step_seq}`.
    pub provenance: Vec<String>,
}

/// Backfill report (D-8): idempotent by content hash — a second run
/// over unchanged units reports `skipped` only.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct BackfillReport {
    /// Units embedded this run (changed or new).
    pub embedded: usize,
    /// Units skipped (stored `content_hash` matches — dal.rs:288 gate).
    pub skipped: usize,
    /// Salience rows recomputed for touched units (D-3 recompute).
    pub salience_updated: usize,
}

/// A compression request (A3 ruling: T5 pins the shape, T6 fills it).
/// Field types mirror [`crate::memory::SummaryRecord`] (tier `i64`,
/// nullable scope anchor, id provenance, pass-injected day).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CompressionRequest {
    /// Target summary tier the transition promotes into (1–3).
    pub target_tier: i64,
    /// Scene/arc anchor for the digest (nullable, §6.5).
    pub scope: Option<String>,
    /// Source ids the transition consumes (chronicle or lower-tier ids).
    pub source_ids: Vec<String>,
    /// In-game day the request was raised (pass-injected, no clock).
    pub day: i64,
}

/// The compression-check hook (D-5/A3): a PURE fn pointer on the pass —
/// no captures ([`crate::flow::StageFn`] constraint). T5 ships
/// [`compression_check_noop`](super::compression_check_noop) → `Ok(None)`;
/// T6 swaps in the real tier-transition stage at pass assembly.
pub type CompressionCheck =
    fn(&RecallContext<'_>) -> Result<Option<CompressionRequest>, RecallError>;

/// Everything one recall pass knows (D-2): caller-set inputs, the
/// deferred-salience seams (D-3), the compression hook (D-5), and
/// pipeline scratch the stages exchange (T4 `TurnContext` precedent).
/// Stage bodies are bare fn pointers — all state rides here, including
/// the store reference (A2: thin adapters do DIRECT `&Store` writes in
/// the caller's staged txn — no `Effect::StoreWrite` bridge).
pub struct RecallContext<'a> {
    // --- caller-set inputs -------------------------------------------------
    /// The campaign store (reads + staged-txn writes; A2).
    pub store: &'a Store,
    /// Pass id this recall runs under (§1.2 grammar; caller-owned).
    pub pass_id: String,
    /// In-game day the pass runs on — pass-injected, NEVER wall clock
    /// (D4). Drives recency decay + the hot window.
    pub day: i64,
    /// Pre-embedded query vector (caller-driven orchestrator embeds via
    /// `Role::Embedding`, D-7); `None` ⇒ episodic scores floor at 0.0.
    pub query_vector: Option<Vec<f32>>,
    /// Current scene scope (§3.3) — scene bias: current scope first.
    pub current_scope: Option<String>,
    /// Neighbor scopes — scene bias: neighbors second. Empty ⇒ neutral.
    pub neighbor_scopes: Vec<String>,
    /// Exact lore ids for fixed-knowledge lookups (D-4); a dangling id
    /// is [`RecallError::MissingEmbedding`], named.
    pub fixed_lore_ids: Vec<String>,
    /// Exact state pointers — verbatim passthrough, never fuzzy (D-4).
    pub state_ids: Vec<UnitRef>,

    // --- deferred salience seams (D-3; empty ⇒ neutral 0.0, A4) ------------
    /// Tracker topic weights keyed by unit id (T4 output not wired).
    pub topic_weights: BTreeMap<String, f64>,
    /// Canon/protected-list ids (§7.1) ⇒ [`CANON_BOOST`](super::salience::CANON_BOOST).
    pub canon_ids: Vec<String>,
    /// Relationship-strength bonuses keyed by unit id (§4.2).
    pub relationship_bonus: BTreeMap<String, f64>,
    /// Player-attention ids ⇒ [`PLAYER_ATTENTION_BOOST`](super::salience::PLAYER_ATTENTION_BOOST).
    pub attention_ids: Vec<String>,

    // --- compression hook (D-5) ---------------------------------------------
    /// The compression check; T5 default = noop → `Ok(None)` (A3).
    pub compression_check: CompressionCheck,

    // --- pipeline scratch (stage ⇄ stage handshake) -------------------------
    /// Bucketed candidate inventory (bucketing stage → retrieval).
    pub bucketed: Option<BucketedCandidates>,
    /// Ranked output (retrieval fills unsorted; the rank stage sorts —
    /// score desc, tie-break `(kind, id)` asc, D-6).
    pub ranked: Vec<RankedItem>,
    /// The compression hook's output (compression_check stage → later
    /// stages; T5's noop always leaves it `None`, T6 consumes it).
    pub compression_request: Option<CompressionRequest>,
}

/// The bucketing stage's output: candidates pre-assigned to buckets
/// (pure classification; retrieval consumes it). Explicit assignments
/// (`fixed_lore`, `state`) win over the episodic flat scan.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct BucketedCandidates {
    /// Units for vec1 similarity (embeddings minus explicit buckets).
    pub episodic: Vec<UnitRef>,
    /// Lore ids for exact lookups (fixed knowledge).
    pub fixed_lore: Vec<UnitRef>,
    /// State pointers for verbatim passthrough.
    pub state: Vec<UnitRef>,
}

impl<'a> RecallContext<'a> {
    /// Fresh context: empty seams, noop compression hook, empty scratch.
    pub fn new(store: &'a Store, pass_id: &str, day: i64) -> Self {
        Self {
            store,
            pass_id: pass_id.to_string(),
            day,
            query_vector: None,
            current_scope: None,
            neighbor_scopes: Vec::new(),
            fixed_lore_ids: Vec::new(),
            state_ids: Vec::new(),
            topic_weights: BTreeMap::new(),
            canon_ids: Vec::new(),
            relationship_bonus: BTreeMap::new(),
            attention_ids: Vec::new(),
            compression_check: super::compression_check_noop,
            bucketed: None,
            ranked: Vec::new(),
            compression_request: None,
        }
    }
}

impl Clone for RecallContext<'_> {
    fn clone(&self) -> Self {
        Self {
            store: self.store,
            pass_id: self.pass_id.clone(),
            day: self.day,
            query_vector: self.query_vector.clone(),
            current_scope: self.current_scope.clone(),
            neighbor_scopes: self.neighbor_scopes.clone(),
            fixed_lore_ids: self.fixed_lore_ids.clone(),
            state_ids: self.state_ids.clone(),
            topic_weights: self.topic_weights.clone(),
            canon_ids: self.canon_ids.clone(),
            relationship_bonus: self.relationship_bonus.clone(),
            attention_ids: self.attention_ids.clone(),
            compression_check: self.compression_check,
            bucketed: self.bucketed.clone(),
            ranked: self.ranked.clone(),
            compression_request: self.compression_request.clone(),
        }
    }
}
