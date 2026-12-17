//! Chapter-distill driver (task 0010-T11, A5/§2.4): the day-range
//! tier-1+2 → ONE tier-3 distillation driver — the scheduled-
//! distillation counterpart of [`distill_scope`](super::transitions::distill_scope)
//! (scope-anchored) that the chapter-close pipeline (A7) stages inside
//! its own transaction.
//!
//! # Shape (plan/stage split — A7/R3 staging-without-commit)
//!
//! The write path is split so the pipeline can STAGE the distillate
//! without an internal commit: [`plan_chapter_distill`] is the pure
//! compute half (store reads + window selection + model call + hash
//! gate → a [`ChapterDistillPlan`] value, ZERO writes), and
//! [`stage_chapter_distill`] is the write half (the single
//! `create_summary` INSERT inside the caller's open staged txn —
//! recall A2 precedent; `Store::begin` before the pipeline,
//! `Store::checkpoint` at the barrier commits it, `Store::abort`
//! discards it). A failed plan commits nothing because nothing was
//! written — the ordering contract is verbatim from transitions.rs:
//! model call FIRST, hash gate, then write (pin 6).
//!
//! # Range membership (A5 plan-time decision)
//!
//! [`SummaryRecord`] carries a `day` field (every transition writes the
//! pass-injected day into it), so window membership resolves directly
//! against the row — no source-chain walk into the chronicle:
//! `from <= row.day <= to`, BOTH bounds INCLUSIVE (chapter_range
//! semantics, chapters/dal.rs). Material = tier-1 AND tier-2 rows in
//! the window; tier-3 rows are the output tier, never re-distilled.
//! Material reaches the model in recall order `(day, pass_id, step_seq)`
//! — the chronicle query order chapter_range matches (A5).
//!
//! # Pins
//!
//! - **P1** empty material ⇒ [`ChapterDistillPlan::Noop`]: no tier-3
//!   row, NO model call, zero writes. An inverted window (`from > to`)
//!   is a named [`CompactionError::InvalidPlan`] refusal, never silent.
//! - **P4** the tier-3 row's `source_ids` cite the consumed tier ids,
//!   so the drill chain tier3→tier2→tier1→chronicle holds end to end
//!   via `summary_sources` (retrieval.rs:118-126 precedent).
//! - **D-4** idempotency: re-running with unchanged material derives
//!   the same ids (same pass_id + fresh allocator state) and the hash
//!   gate returns [`ChapterDistillPlan::Skipped`] — zero writes.
//! - **STATE-VS-HISTORY** (§2.6): the driver touches ONLY the
//!   summaries-tier tables (`list_summaries` reads, `create_summary`
//!   writes) — live-state tables (edges/cohesion/inventories/beliefs/
//!   reputation) are never read or written.

use crate::compaction::check::derive_watermark;
use crate::compaction::error::CompactionError;
use crate::compaction::transitions::{
    advance_watermark, call_summarizer, content_hash_of, ensure_valid_id, find_row, summary_id_for,
};
use crate::compaction::types::{CompactionContext, CompactionReport};
use crate::llm::LlmClient;
use crate::memory::{SummaryRecord, create_summary, list_summaries};

/// The prompt `kind` for a chapter distillate (deterministic assembly —
/// `transition_prompt` embeds it verbatim; D4 determinism contract).
pub const CHAPTER_DISTILL_KIND: &str = "chapter distillate";

// --- pure cores ------------------------------------------------------------------

/// Internal recall-order sort key: `(day, pass_id, step_seq, full id)`.
type RecallKey = (i64, String, usize, String);

/// Window membership + tier filter (A5): the tier-1/tier-2 rows whose
/// `day` falls inside `[from, to]` — BOTH bounds INCLUSIVE
/// (chapter_range semantics) — in recall order `(day, pass_id, step_seq)`
/// matching the chronicle query order (A5). Tier-3 rows never re-enter
/// (output tier). The `summary_id` `{pass_id}#{step_seq}` split yields
/// the sort key; an unparseable step_seq sorts last, the full id the
/// final tiebreak (deterministic total order).
pub fn chapter_material(rows: &[SummaryRecord], from: i64, to: i64) -> Vec<&SummaryRecord> {
    let mut material: Vec<(&SummaryRecord, RecallKey)> = rows
        .iter()
        .filter(|r| (r.tier == 1 || r.tier == 2) && from <= r.day && r.day <= to)
        .map(|r| {
            let mut parts = r.summary_id.split('#');
            let pass = parts.next().unwrap_or_default().to_string();
            let step = parts
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(usize::MAX);
            (r, (r.day, pass, step, r.summary_id.clone()))
        })
        .collect();
    material.sort_by(|a, b| a.1.cmp(&b.1));
    material.into_iter().map(|(r, _)| r).collect()
}

// --- the plan (pure compute — zero writes) ----------------------------------------

/// What [`plan_chapter_distill`] decided — the closed outcome of one
/// distill run BEFORE any row is written (the stage half decides what
/// becomes durable; the close pipeline stages `Write` inside its txn).
#[derive(Clone, Debug, PartialEq)]
pub enum ChapterDistillPlan {
    /// P1 — the window holds no tier-1/2 material: no tier-3 row, no
    /// model call, zero writes. `report` is the no-op report (all
    /// counts zero; watermark = the durable view).
    Noop { report: CompactionReport },
    /// D-4 — the derived summary id already carries the same
    /// `content_hash`: unchanged material, zero writes.
    Skipped { report: CompactionReport },
    /// The ONE tier-3 row to stage inside the caller's open txn via
    /// [`stage_chapter_distill`] (`source_ids` = consumed tier ids, P4).
    Write { record: SummaryRecord },
}

/// Plan one chapter-distill run over the day window `[from, to]`
/// (BOTH bounds INCLUSIVE — A5; an inverted window is a named
/// [`CompactionError::InvalidPlan`] refusal). PURE COMPUTE — reads the
/// summaries tables and makes the model call, but writes NOTHING
/// (A7/R3 staging shape): the caller stages the returned plan inside
/// its own open txn via [`stage_chapter_distill`].
///
/// Ordering contract (transitions.rs verbatim): window selection → id
/// derivation → model call FIRST (failure ⇒ nothing written, pin 6) →
/// D-4 hash gate → the [`ChapterDistillPlan::Write`] value. Empty
/// material ⇒ [`ChapterDistillPlan::Noop`] with NO model call (P1).
/// The id allocator advances only when an id is derived (Noop
/// consumes none — transitions.rs ordering).
pub async fn plan_chapter_distill(
    ctx: &mut CompactionContext<'_>,
    client: &LlmClient,
    from: i64,
    to: i64,
) -> Result<ChapterDistillPlan, CompactionError> {
    if from > to {
        return Err(CompactionError::InvalidPlan {
            reason: format!("chapter-distill window is empty: from {from} > to {to}"),
        });
    }
    let rows = list_summaries(ctx.store, None, None)?;
    let material = chapter_material(&rows, from, to);
    // P1: empty material ⇒ no tier-3 row, no model call, zero writes.
    if material.is_empty() {
        return Ok(ChapterDistillPlan::Noop {
            report: CompactionReport {
                watermark_after: derive_watermark(&rows),
                ..CompactionReport::default()
            },
        });
    }

    // D-4: derive the id BEFORE the model call (transitions.rs ordering);
    // the allocator advances only when an id is derived.
    let summary_id = summary_id_for(&ctx.pass_id, ctx.next_step_seq);
    ensure_valid_id(&summary_id)?;
    ctx.next_step_seq += 1;

    let material_pairs: Vec<(String, String)> = material
        .iter()
        .map(|r| (r.summary_id.clone(), r.content.clone()))
        .collect();
    // Model call FIRST (pin 6): failure here ⇒ nothing written.
    let content = call_summarizer(client, CHAPTER_DISTILL_KIND, &material_pairs).await?;
    let content_hash = content_hash_of(&content);

    // D-4 gate: same derived id + same content hash ⇒ unchanged
    // material ⇒ skip, zero writes.
    if find_row(&rows, &summary_id).is_some_and(|r| r.content_hash == content_hash) {
        return Ok(ChapterDistillPlan::Skipped {
            report: CompactionReport {
                skipped: 1,
                watermark_after: derive_watermark(&rows),
                ..CompactionReport::default()
            },
        });
    }

    // P4: `source_ids` = the consumed tier ids (sorted, deduped —
    // determinism, distill_scope/check.rs precedent); the drill chain
    // tier3→tier2→tier1→chronicle then holds via `summary_sources`.
    let mut source_ids: Vec<String> = material.iter().map(|r| r.summary_id.clone()).collect();
    source_ids.sort();
    source_ids.dedup();

    Ok(ChapterDistillPlan::Write {
        record: SummaryRecord {
            summary_id,
            tier: 3,
            scope: ctx.current_scope.clone(),
            content,
            content_hash,
            source_ids,
            day: ctx.day,
        },
    })
}

// --- the stage (the ONLY write step — rides the caller's open txn) ----------------

/// Stage a [`ChapterDistillPlan`] (A7/R3 staging-without-commit):
/// [`ChapterDistillPlan::Write`] performs the single `create_summary`
/// INSERT inside the caller's OPEN staged txn (`Store::begin` before the
/// pipeline; `Store::checkpoint` at the barrier commits; `Store::abort`
/// discards — recall A2 precedent; `create_summary` rides the open txn,
/// dal.rs). `Noop`/`Skipped` write NOTHING and return their carried
/// report unchanged, so the pipeline sees one uniform stage call.
/// After a staged write the driver-owned watermark advances and the
/// report's `watermark_after` is re-derived from the durable view —
/// same-connection reads see the staged row (pin: staged rows visible
/// inside the open txn, absent after abort).
pub fn stage_chapter_distill(
    ctx: &mut CompactionContext<'_>,
    plan: ChapterDistillPlan,
) -> Result<CompactionReport, CompactionError> {
    match plan {
        ChapterDistillPlan::Noop { report } | ChapterDistillPlan::Skipped { report } => Ok(report),
        ChapterDistillPlan::Write { record } => {
            create_summary(ctx.store, &record)?;
            advance_watermark(ctx);
            let rows = list_summaries(ctx.store, None, None)?;
            Ok(CompactionReport {
                distilled: 1,
                watermark_after: derive_watermark(&rows),
                ..CompactionReport::default()
            })
        }
    }
}
