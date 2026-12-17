//! Tier-transition machinery (§6.5:1269-1290; AC6): the pure cores +
//! the caller-driven async drivers for 0→1, 1→2, and 2→3.
//!
//! # Layering (t6-brief D-1/D-3)
//!
//! * **Pure cores** (store-free): summary-id grammar, content hashing,
//!   watermark derivation, uncaptured-material scans, provenance assembly
//!   — deterministic, unit-testable without a model or a store.
//! * **Drivers** (async, A5 caller-driven — no scheduler, no background
//!   tasks): `promote_turn_summary` (0→1, T4 output in, no model call),
//!   `compact_scene_arc` (1→2), `distill_scope` (2→3). Model calls run
//!   FIRST (all of them), tier rows are written only after every call
//!   succeeds — a failed transition never commits and the lower tier
//!   stays intact (§6.5:1283-86; pin 6). Writes go through `create_summary`
//!   (D-4) and ride the caller's staged txn (recall A2 precedent).
//!
//! # Supersede, never delete (§6.5:1287-90; AC6)
//!
//! Tier rows are never hard-deleted: a re-summarization under the same
//! `summary_id` replaces the row via `create_summary`'s delete+insert
//! (D-7 precedent dal.rs:412-414, 432-437), and lower-tier rows survive
//! every transition so drill-down to tier 0 always works. The chronicle
//! (tier 0) is immutable and never touched here.
//!
//! # Idempotency (D-4)
//!
//! Every write recomputes `content_hash = sha256(content)` and skips the
//! row when a stored row with the SAME `summary_id` already carries the
//! SAME hash (embedding_unchanged precedent dal.rs:288) — re-running
//! compaction with unchanged material is a no-op (zero writes). Re-runs
//! derive the same ids by reusing the same `pass_id` + fresh allocator
//! state (`CompactionContext::new`).

use crate::campaign::sha256_hex;
use crate::characters::get_character;
use crate::compaction::check::uncaptured_tier1;
use crate::compaction::error::CompactionError;
use crate::compaction::types::{CompactionContext, CompactionReport};
use crate::ids::EntityId;
use crate::llm::{ChatMsg, LlmClient, Role};
use crate::memory::{
    SoulRecord, SummaryRecord, create_summary, get_soul, list_summaries, upsert_soul,
};

// --- pure cores ---------------------------------------------------------------

/// The `{pass_id}#{step_seq}` summary-id grammar (D-4): exactly one `#`
/// separator, both segments non-empty — the shape `list_summaries`/
/// `summary_sources` round-trip and the T3 grammar pin enforces
/// (tests/memory.rs:562-568). T6 emits ids in exactly this shape.
pub fn valid_summary_id(id: &str) -> bool {
    let mut parts = id.split('#');
    let (Some(pass_id), Some(step_seq), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !pass_id.is_empty() && !step_seq.is_empty()
}

/// Derive one summary id from the caller-owned pass id + step seq (D-4:
/// caller-derived, no new ID domain — the chronicle record-id pattern).
pub fn summary_id_for(pass_id: &str, step_seq: usize) -> String {
    format!("{pass_id}#{step_seq}")
}

/// The content hash of a summary body (D-4: sha256 of `content`, the
/// idempotency key — same hash as the embedding write-path gate).
pub fn content_hash_of(content: &str) -> String {
    sha256_hex(content.as_bytes())
}

/// Provenance assembly for a tier-2 digest (D-3): the consumed tier-1
/// summary ids FIRST, then the chronicle ids for the covered ranges —
/// the tier-1 rows' own `source_ids`, first-appearance order, deduped
/// (tier 2/3 rows carry lower-tier ids; chronicle ids keep tier-0
/// drill-down direct, dal.rs:417-419, types.rs:86-87).
pub fn tier2_source_ids(tier1: &[SummaryRecord]) -> Vec<String> {
    let mut out: Vec<String> = tier1.iter().map(|r| r.summary_id.clone()).collect();
    for row in tier1 {
        for id in &row.source_ids {
            if !out.contains(id) {
                out.push(id.clone());
            }
        }
    }
    out
}

// --- driver helpers ------------------------------------------------------------

/// The stored row carrying `summary_id`, if any (idempotency-gate lookup
/// over a prior scan; deterministic).
pub(super) fn find_row<'a>(
    rows: &'a [SummaryRecord],
    summary_id: &str,
) -> Option<&'a SummaryRecord> {
    rows.iter().find(|r| r.summary_id == summary_id)
}

/// Advance the driver-owned watermark to `day` after a committing 1→2/2→3
/// run (A3: the watermark tracks the last compaction day; 0→1 never moves
/// it — tier-1 rows are the material, not the compaction).
pub(super) fn advance_watermark(ctx: &mut CompactionContext<'_>) {
    let day = ctx.day;
    ctx.watermark_day = Some(ctx.watermark_day.map_or(day, |w| w.max(day)));
}

/// The watermark view after a run: derived from durable tier state
/// (max day over tier 2/3 rows) — the store-authoritative counterpart
/// of the driver-owned field (A3).
fn watermark_after(rows: &[SummaryRecord]) -> Option<i64> {
    crate::compaction::check::derive_watermark(rows)
}

/// Refuse a malformed derived summary id by name (D-4 grammar).
pub(super) fn ensure_valid_id(id: &str) -> Result<(), CompactionError> {
    if valid_summary_id(id) {
        Ok(())
    } else {
        Err(CompactionError::InvalidPlan {
            reason: format!("summary id `{id}` violates the {{pass_id}}#{{step_seq}} grammar"),
        })
    }
}

/// 0→1 — promote one §6.1 per-turn summary (T4 output) into a tier-1
/// [`SummaryRecord`] (A2 ruling: T6 owns `promote_turn_summary`; T4/T8
/// invoke at turn end — no scheduler). `turn_summary` is the pipeline's
/// summary text verbatim; `chronicle_ids` are that turn's chronicle ids
/// (tier-1 sources are chronicle ids, dal.rs:417-419; empty ⇒ named
/// [`CompactionError::InvalidPlan`] — provenance is mandatory).
///
/// No model call: this PROMOTES existing text (§6.5:1272-74). The write
/// is gated by the D-4 content-hash idempotency rule: a stored row with
/// the same derived id and hash ⇒ skipped, zero writes.
pub async fn promote_turn_summary(
    ctx: &mut CompactionContext<'_>,
    turn_summary: &str,
    chronicle_ids: &[String],
) -> Result<CompactionReport, CompactionError> {
    if chronicle_ids.is_empty() {
        return Err(CompactionError::InvalidPlan {
            reason: "turn summary promotion requires at least one source chronicle id".to_string(),
        });
    }
    let summary_id = summary_id_for(&ctx.pass_id, ctx.next_step_seq);
    ensure_valid_id(&summary_id)?;
    ctx.next_step_seq += 1;

    let rows = list_summaries(ctx.store, Some(1), None)?;
    let content_hash = content_hash_of(turn_summary);
    if find_row(&rows, &summary_id).is_some_and(|r| r.content_hash == content_hash) {
        // D-4 gate: unchanged content under the same id ⇒ no-op.
        return Ok(CompactionReport {
            skipped: 1,
            watermark_after: watermark_after(&rows),
            ..CompactionReport::default()
        });
    }

    create_summary(
        ctx.store,
        &SummaryRecord {
            summary_id: summary_id.clone(),
            tier: 1,
            scope: ctx.current_scope.clone(),
            content: turn_summary.to_string(),
            content_hash,
            source_ids: chronicle_ids.to_vec(),
            day: ctx.day,
        },
    )?;
    Ok(CompactionReport {
        promoted: 1,
        watermark_after: watermark_after(&rows),
        ..CompactionReport::default()
    })
}

// --- 1→2 / 2→3 drivers (model call FIRST — atomicity) -------------------------

/// The model-facing prompt for a tier transition: deterministic
/// assembly (`[summary_id] content` lines) so a fixed FakeTransport in
/// tests yields fixed digests (D4 determinism — no wall clock, no
/// randomness anywhere in the driver).
pub(super) fn transition_prompt(kind: &str, material: &[(String, String)]) -> String {
    let mut out = format!(
        "You are the §6.5 compaction summarizer. Produce one {kind} \
         from the material below. Preserve names, facts, and provenance \
         ids verbatim; invent nothing.\n\n"
    );
    for (id, content) in material {
        out.push_str(&format!("[{id}] {content}\n"));
    }
    out
}

/// The one model call a tier transition makes ([`Role::Summarization`],
/// §6.7): FIRST step of every 1→2/2→3 run — failure here means nothing
/// was written (atomicity, §6.5:1283-86; pin 6).
pub(super) async fn call_summarizer(
    client: &LlmClient,
    kind: &str,
    material: &[(String, String)],
) -> Result<String, CompactionError> {
    let messages = vec![
        ChatMsg::system("You compact tiered campaign memory. Output only the digest text."),
        ChatMsg::user(&transition_prompt(kind, material)),
    ];
    client
        .chat(Role::Summarization, &messages)
        .await
        .map_err(CompactionError::ModelCall)
}

/// 1→2 — aggregate the uncaptured tier-1 summaries into ONE scene/arc
/// digest (tier-2 row) at the pass-injected scope anchor (§6.5:1275-77;
/// D-3). Material = every tier-1 row no tier 2/3 row has consumed
/// ([`uncaptured_tier1`]); empty material ⇒ no-op empty report.
///
/// The new row's `source_ids` = consumed tier-1 ids + the chronicle ids
/// those tier-1 rows cite ([`tier2_source_ids`]) — drill-down to tier 0
/// stays direct (dal.rs:417-419). Lower-tier rows SURVIVE
/// (supersede-never-delete, §6.5:1287-90). Ordering: model call FIRST,
/// then the content-hash idempotency gate (D-4), then the write — a
/// failed model call commits nothing (pin 6).
pub async fn compact_scene_arc(
    ctx: &mut CompactionContext<'_>,
    client: &LlmClient,
) -> Result<CompactionReport, CompactionError> {
    let rows = list_summaries(ctx.store, None, None)?;
    let material = uncaptured_tier1(&rows);
    if material.is_empty() {
        return Ok(CompactionReport {
            watermark_after: watermark_after(&rows),
            ..CompactionReport::default()
        });
    }
    let summary_id = summary_id_for(&ctx.pass_id, ctx.next_step_seq);
    ensure_valid_id(&summary_id)?;
    ctx.next_step_seq += 1;

    let material_pairs: Vec<(String, String)> = material
        .iter()
        .map(|r| (r.summary_id.clone(), r.content.clone()))
        .collect();
    let content = call_summarizer(client, "scene/arc digest", &material_pairs).await?;
    let content_hash = content_hash_of(&content);

    // D-4 gate: same id + same hash ⇒ unchanged material, no write.
    if find_row(&rows, &summary_id).is_some_and(|r| r.content_hash == content_hash) {
        return Ok(CompactionReport {
            skipped: 1,
            watermark_after: watermark_after(&rows),
            ..CompactionReport::default()
        });
    }

    create_summary(
        ctx.store,
        &SummaryRecord {
            summary_id,
            tier: 2,
            scope: ctx.current_scope.clone(),
            content,
            content_hash,
            source_ids: tier2_source_ids(&material),
            day: ctx.day,
        },
    )?;
    advance_watermark(ctx);
    let rows = list_summaries(ctx.store, None, None)?;
    Ok(CompactionReport {
        digested: 1,
        watermark_after: watermark_after(&rows),
        ..CompactionReport::default()
    })
}

/// 2→3 — distill tier-2 rows into ONE tier-3 snapshot (§6.5:1278-80;
/// D-3): the caller-driven scheduled-distillation driver (A5 — no
/// scheduler in repo; the volume trigger in
/// [`compression_check_tiers`](super::check::compression_check_tiers)
/// only SIGNALS it). `scope` `Some(s)` distills the tier-2 rows anchored
/// at `s`; `None` distills every tier-2 row. The new row is anchored at
/// the pass-injected [`CompactionContext::current_scope`] (nullable —
/// T7 loads snapshots by anchor), `source_ids` = the tier-2 ids
/// consumed (sorted, deduped — determinism). Lower tiers survive.
///
/// Same ordering as [`compact_scene_arc`]: model call FIRST, hash gate,
/// then the write; empty material ⇒ no-op empty report.
pub async fn distill_scope(
    ctx: &mut CompactionContext<'_>,
    client: &LlmClient,
    scope: Option<&str>,
) -> Result<CompactionReport, CompactionError> {
    let rows = list_summaries(ctx.store, None, None)?;
    let material: Vec<&SummaryRecord> = rows
        .iter()
        .filter(|r| match scope {
            Some(s) => r.scope.as_deref() == Some(s),
            None => true,
        })
        .filter(|r| r.tier == 2)
        .collect();
    if material.is_empty() {
        return Ok(CompactionReport {
            watermark_after: watermark_after(&rows),
            ..CompactionReport::default()
        });
    }
    let summary_id = summary_id_for(&ctx.pass_id, ctx.next_step_seq);
    ensure_valid_id(&summary_id)?;
    ctx.next_step_seq += 1;

    let material_pairs: Vec<(String, String)> = material
        .iter()
        .map(|r| (r.summary_id.clone(), r.content.clone()))
        .collect();
    let content = call_summarizer(client, "world-fact snapshot", &material_pairs).await?;
    let content_hash = content_hash_of(&content);

    // D-4 gate: same id + same hash ⇒ unchanged material, no write.
    if find_row(&rows, &summary_id).is_some_and(|r| r.content_hash == content_hash) {
        return Ok(CompactionReport {
            skipped: 1,
            watermark_after: watermark_after(&rows),
            ..CompactionReport::default()
        });
    }

    let mut source_ids: Vec<String> = material.iter().map(|r| r.summary_id.clone()).collect();
    source_ids.sort();
    source_ids.dedup();

    create_summary(
        ctx.store,
        &SummaryRecord {
            summary_id,
            tier: 3,
            scope: ctx.current_scope.clone(),
            content,
            content_hash,
            source_ids,
            day: ctx.day,
        },
    )?;
    advance_watermark(ctx);
    let rows = list_summaries(ctx.store, None, None)?;
    Ok(CompactionReport {
        distilled: 1,
        watermark_after: watermark_after(&rows),
        ..CompactionReport::default()
    })
}

// --- souls (§8 request→validate→apply; D-5) ------------------------------------

/// The request→validate→apply soul update (D-5; dal.rs:558-560 "never
/// patched cell-wise"): `payload` REPLACES the soul wholesale via
/// [`upsert_soul`](crate::memory::upsert_soul). Validation = the T6
/// write-time char_id gate T3 deferred (dal.rs:560-562): `char_id`
/// must parse (§1.2 grammar) AND resolve via
/// [`get_character`](crate::characters::get_character) (GM view —
/// existence-only per A4); absent ⇒ named
/// [`CompactionError::UnknownCharacter`], NO upsert (pin 7).
///
/// Idempotency (D-4 pattern): a stored soul with the same
/// `content_hash` ⇒ skipped, no upsert. `content_hash` = sha256 of the
/// canonical payload JSON (the SoulRecord change-detection field,
/// types.rs:102-103). Souls stay OUT of the summaries table — the
/// soul_records table boundary IS the compression exemption
/// (§6.5:1291-95); no tier transition touches them.
pub fn apply_soul_update(
    ctx: &mut CompactionContext<'_>,
    char_id: &str,
    payload: serde_json::Value,
) -> Result<CompactionReport, CompactionError> {
    let id = EntityId::parse(char_id).map_err(|e| CompactionError::InvalidPlan {
        reason: format!("soul char_id `{char_id}` fails the §1.2 id grammar: {e}"),
    })?;
    // Validate: existence-only GM-view lookup (A4) — the gate T3
    // deferred to T6 (dal.rs:560-562). Absent ⇒ named refusal.
    if get_character(ctx.store, &id, None)?.is_none() {
        return Err(CompactionError::UnknownCharacter {
            char_id: char_id.to_string(),
        });
    }
    let payload_json =
        serde_json::to_string(&payload).map_err(|e| CompactionError::InvalidPlan {
            reason: format!("soul payload serialization failed: {e}"),
        })?;
    let content_hash = content_hash_of(&payload_json);

    // D-4 gate: unchanged payload under the same char_id ⇒ no-op.
    if get_soul(ctx.store, char_id)?.is_some_and(|s| s.content_hash == content_hash) {
        return Ok(CompactionReport {
            skipped: 1,
            ..CompactionReport::default()
        });
    }

    upsert_soul(
        ctx.store,
        &SoulRecord {
            char_id: char_id.to_string(),
            content_hash,
            payload,
            updated_day: ctx.day,
        },
    )?;
    Ok(CompactionReport {
        souls_updated: 1,
        ..CompactionReport::default()
    })
}
