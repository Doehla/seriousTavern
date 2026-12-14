//! Hot-window retrieval + ranking (§6.4:1247-1253, D-6): the
//! never-whole-chronicle retrieval surface (recent days ∪ active
//! scopes ∪ salient anchors), scene bias, and the deterministic
//! total-order rank. PURE cores + thin stage adapter (A2).

use crate::chronicle::{ChronicleRecord, RecordFilter, query as chronicle_query};
use crate::flow::{Effect, FlowError};
use crate::memory::{
    UnitKind, cosine_similarity, get_embedding, get_salience, list_salience_at_least,
    list_summaries, summary_sources,
};

use super::error::RecallError;
use super::salience::SALIENT_ANCHOR_THRESHOLD;
use super::types::{Bucket, BucketedCandidates, RankedItem, RecallContext, UnitRef};

// --- constants (D-3/D5 convention: hard-coded named; config later) -----------

/// Recent-days window (D-6a): the hot window's `day_range` spans
/// `RECENT_DAY_WINDOW` inclusive days ending at the pass-injected
/// current day. Pass-injected day only — never wall clock (D4).
pub const RECENT_DAY_WINDOW: i64 = 7;

/// Scene bias (D-4: current scope FIRST, neighbors SECOND): additive
/// score bonus for units whose scope matches the scene. Empty scopes
/// ⇒ neutral 0.0 (A4 convention).
pub const SCENE_BIAS_CURRENT: f64 = 0.1;
/// Neighbor-scope bias — smaller than [`SCENE_BIAS_CURRENT`] so the
/// current scope always outranks neighbors at equal base score.
pub const SCENE_BIAS_NEIGHBOR: f64 = 0.05;

// --- PURE cores ----------------------------------------------------------------

/// PURE hot-window filter builder (D-6): ALWAYS emits a `day_range`
/// clause — the structural no-full-scan pin (test 2). Every chronicle
/// query the retrieval stage issues carries
/// `day >= current_day - RECENT_DAY_WINDOW + 1 AND day <= current_day`
/// (gs:1251-1253: recall never scans the whole chronicle).
pub fn hot_window_filter(current_day: i64, scope: Option<&str>) -> RecordFilter {
    RecordFilter {
        day: None,
        day_range: Some((current_day - RECENT_DAY_WINDOW + 1, current_day)),
        scope: scope.map(str::to_string),
        rtype: None,
        visibility: None,
    }
}

/// PURE scene-bias resolution (D-4): the unit's scope vs the scene —
/// current scope ⇒ [`SCENE_BIAS_CURRENT`], neighbor ⇒
/// [`SCENE_BIAS_NEIGHBOR`], anything else (incl. `None`) ⇒ neutral
/// 0.0.
pub fn scene_bias(unit_scope: Option<&str>, ctx: &RecallContext<'_>) -> f64 {
    let Some(scope) = unit_scope else {
        return 0.0;
    };
    if ctx.current_scope.as_deref() == Some(scope) {
        SCENE_BIAS_CURRENT
    } else if ctx.neighbor_scopes.iter().any(|s| s == scope) {
        SCENE_BIAS_NEIGHBOR
    } else {
        0.0
    }
}

/// Rank order tie-break: kind asc by storage token (`lore` <
/// `summary`; `UnitKind` carries no `Ord`), then id asc.
fn kind_rank(kind: &UnitKind) -> u8 {
    match kind {
        UnitKind::Lore => 0,
        UnitKind::Summary => 1,
    }
}

/// PURE ranking core (D-6): deterministic total order — score desc,
/// tie-break `(kind, id)` asc. NaN-safe (`partial_cmp` fallback =
/// Equal keeps the tie-break chain authoritative).
pub fn rank(items: Vec<RankedItem>) -> Vec<RankedItem> {
    let mut sorted = items;
    sorted.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| kind_rank(&a.unit.kind).cmp(&kind_rank(&b.unit.kind)))
            .then_with(|| a.unit.id.cmp(&b.unit.id))
    });
    sorted
}

/// The active-scope list in bias order: current scope first, then
/// neighbors (deduped, empties dropped). Empty ⇒ no bias, neutral
/// order (D-4).
pub fn active_scopes(ctx: &RecallContext<'_>) -> Vec<String> {
    let mut scopes: Vec<String> = Vec::new();
    if let Some(scope) = &ctx.current_scope
        && !scope.is_empty()
    {
        scopes.push(scope.clone());
    }
    for neighbor in &ctx.neighbor_scopes {
        if !neighbor.is_empty() && !scopes.contains(neighbor) {
            scopes.push(neighbor.clone());
        }
    }
    scopes
}

/// One summary's scope anchor (`None` ⇒ no row or no anchor).
fn summary_scope(ctx: &RecallContext<'_>, id: &str) -> Result<Option<String>, RecallError> {
    for record in list_summaries(ctx.store, None, None)? {
        if record.summary_id == id {
            return Ok(record.scope);
        }
    }
    Ok(None)
}

/// Provenance ids (D-6): lore id; summary `source_ids` via
/// `summary_sources` (chronicle/summary ids — tier drill-down, AC6).
fn unit_provenance(
    ctx: &RecallContext<'_>,
    reference: &UnitRef,
) -> Result<Vec<String>, RecallError> {
    match reference.kind {
        UnitKind::Lore => Ok(vec![reference.id.clone()]),
        UnitKind::Summary => summary_sources(ctx.store, &reference.id).map_err(RecallError::from),
    }
}

/// Chronicle record id (OQ-1 grammar `{pass_id}#{step_seq}`;
/// record.rs:16-18 — the module-private `record_id` mirrored here so
/// hot-window rows can ride provenance).
fn record_ref_id(record: &ChronicleRecord) -> String {
    format!("{}#{}", record.pass_id, record.step_seq)
}

/// Stored salience score (no row yet ⇒ neutral 0.0) — fixed-knowledge
/// and state buckets score on the stored derived value (never fuzzy).
fn stored_score(ctx: &RecallContext<'_>, reference: &UnitRef) -> Result<f64, RecallError> {
    Ok(
        get_salience(ctx.store, reference.kind.clone(), &reference.id)?
            .map(|row| row.score)
            .unwrap_or(0.0),
    )
}

// --- the retrieval stage (thin adapter over the pure cores; A2) --------------

/// Stable stage name (failure reports name it, §9.1).
pub const RETRIEVAL_STAGE: &str = "retrieval";

/// Map a recall error into a named stage failure (§9.1); DAL errors
/// convert via the `From` impls.
fn fail(e: impl Into<RecallError>) -> FlowError {
    FlowError::StageFailed {
        step: RETRIEVAL_STAGE,
        message: e.into().to_string(),
    }
}

/// The `retrieval` stage: scene-aware retrieval over the bucketed
/// inventory + the hot window (recent days ∪ active scopes ∪ salient
/// anchors — NEVER whole-chronicle, D-6). Fills `ctx.ranked` UNSORTED;
/// the rank stage owns the total order.
pub fn retrieval_stage<'a>(
    ctx: &RecallContext<'a>,
) -> Result<(RecallContext<'a>, Vec<Effect>), FlowError> {
    let bucketed: BucketedCandidates = ctx.bucketed.clone().unwrap_or_default();
    let mut items: Vec<RankedItem> = Vec::new();

    // (D-4 episodic) vec1 flat similarity over embeddings; no query
    // vector (or dim drift) ⇒ score floors at 0.0.
    for reference in &bucketed.episodic {
        let embedding =
            get_embedding(ctx.store, reference.kind.clone(), &reference.id).map_err(fail)?;
        let Some(embedding) = embedding else {
            continue; // row vanished post-bucketing: skip, not a caller error
        };
        let mut score = match (&ctx.query_vector, embedding.vector.len()) {
            (Some(qv), len) if qv.len() == len => cosine_similarity(qv, &embedding.vector),
            _ => 0.0,
        };
        if reference.kind == UnitKind::Summary {
            let scope = summary_scope(ctx, &reference.id).map_err(fail)?;
            score += scene_bias(scope.as_deref(), ctx);
        }
        items.push(RankedItem {
            unit: reference.clone(),
            bucket: Bucket::Episodic,
            score,
            provenance: unit_provenance(ctx, reference).map_err(fail)?,
        });
    }

    // (D-4 fixed knowledge) exact lore lookups — dangling ⇒ named error.
    for reference in &bucketed.fixed_lore {
        if get_embedding(ctx.store, reference.kind.clone(), &reference.id)
            .map_err(fail)?
            .is_none()
        {
            return Err(fail(RecallError::MissingEmbedding {
                kind: reference.kind.clone(),
                id: reference.id.clone(),
            }));
        }
        items.push(RankedItem {
            unit: reference.clone(),
            bucket: Bucket::FixedKnowledge,
            score: stored_score(ctx, reference).map_err(fail)?,
            provenance: vec![reference.id.clone()],
        });
    }

    // (D-4 state) exact-ID verbatim passthrough — never fuzzy (gs:1036-38).
    for reference in &bucketed.state {
        items.push(RankedItem {
            unit: reference.clone(),
            bucket: Bucket::State,
            score: stored_score(ctx, reference).map_err(fail)?,
            provenance: vec![reference.id.clone()],
        });
    }

    // (D-6 hot window) recent days ∪ active scopes — both queries carry
    // the builder's day_range (structural no-full-scan pin, test 2).
    let mut hot: Vec<ChronicleRecord> =
        chronicle_query(ctx.store, &hot_window_filter(ctx.day, None), None).map_err(fail)?;
    for scope in active_scopes(ctx) {
        let rows = chronicle_query(ctx.store, &hot_window_filter(ctx.day, Some(&scope)), None)
            .map_err(fail)?;
        for row in rows {
            if !hot.iter().any(|h| record_ref_id(h) == record_ref_id(&row)) {
                hot.push(row);
            }
        }
    }

    // Scene-aware provenance: hot-window records in an item's scope ride
    // along as `{pass_id}#{step_seq}` provenance ids (D-6), deduped.
    for item in &mut items {
        if item.unit.kind != UnitKind::Summary {
            continue;
        }
        let scope = match summary_scope(ctx, &item.unit.id).map_err(fail)? {
            Some(scope) => scope,
            None => continue,
        };
        if scene_bias(Some(&scope), ctx) <= 0.0 {
            continue;
        }
        for record in &hot {
            if record.scope == scope {
                let id = record_ref_id(record);
                if !item.provenance.contains(&id) {
                    item.provenance.push(id);
                }
            }
        }
    }

    // (D-6c salient anchors) safety net: high-salience units missing
    // from the bucket inventory join the output (normal path: none —
    // every embedded unit is already bucketed).
    for kind in [UnitKind::Lore, UnitKind::Summary] {
        let anchors = list_salience_at_least(ctx.store, kind.clone(), SALIENT_ANCHOR_THRESHOLD)
            .map_err(fail)?;
        for anchor in anchors {
            let reference = UnitRef {
                kind: kind.clone(),
                id: anchor.id.clone(),
            };
            if items.iter().any(|item| item.unit == reference) {
                continue;
            }
            items.push(RankedItem {
                unit: reference,
                bucket: Bucket::Episodic,
                score: anchor.score,
                provenance: vec![anchor.id],
            });
        }
    }

    let mut out = ctx.clone();
    out.ranked = items;
    Ok((out, Vec::new()))
}

// --- the rank stage -------------------------------------------------------------

/// Stable stage name (failure reports name it, §9.1).
pub const RANK_STAGE: &str = "rank";

/// The `rank` stage: apply the deterministic total order (score desc,
/// tie-break `(kind, id)` asc — D-6) to the retrieval output.
pub fn rank_stage<'a>(
    ctx: &RecallContext<'a>,
) -> Result<(RecallContext<'a>, Vec<Effect>), FlowError> {
    let mut out = ctx.clone();
    out.ranked = rank(std::mem::take(&mut out.ranked));
    Ok((out, Vec::new()))
}
