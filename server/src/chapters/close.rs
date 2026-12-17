//! The chapter-close pipeline (task 0010-T11, A7/R3): the
//! caller-driven driver that closes a chapter through the staged
//! checkpoint barrier + idempotent save tag, with the chapter-distill
//! half staged inside the SAME transaction.
//!
//! # Staging order (A7/R3 — pinned by tests/chapter_close.rs)
//!
//! a) **Guards (read-only)** — `dal::guard_close`: exists + open +
//!    valid range; the slug is derivable by construction (a parsed
//!    [`EntityId`]'s slug segment is already kebab-case valid per
//!    §1.2, so the close-tag slug needs no further validation).
//! b) **Plan (zero writes)** — [`plan_chapter_distill`] over the day
//!    window `[open_day, close_day]` INCLUSIVE (chapter_range
//!    semantics): model call FIRST, hash gate, no row written yet.
//! c) **Stage** — open the txn (`Store::begin`), then the chapters
//!    row UPDATE + ONE `chapter.close` chronicle event (T10 shape
//!    verbatim) + the tier-3 distillate ([`stage_chapter_distill`];
//!    Noop/Skipped stage nothing).
//! d) **Barrier** — `Store::checkpoint` with the T10 commit-message
//!    format: everything staged in c) becomes durable here.
//! e) **Tag** — [`ensure_close_tag`]: deterministic
//!    `save.tag.<chapter-slug>-close`, idempotent (re-run returns the
//!    existing handle), adjacent to the barrier (P2 — no committed
//!    write lands between d) and e).
//!
//! Failure at a)/b) ⇒ nothing written, nothing to abort (the txn is
//! not open yet). Failure at c) ⇒ `Store::abort` discards the staged
//! row/event/distillate — the store stays byte-invariant (R3).
//! Post-barrier the close is complete; the tag step is re-runnable.
//!
//! # Approval seam (session 4b re-entry)
//!
//! This fn is the manual-close entry (skips detection — brief §2.3);
//! the approval-confirmed close re-enters the same fn. The caller
//! owns the [`CompactionContext`] (pass id, day, id allocator) and
//! the [`LlmClient`]; nothing here schedules or spawns (A5).

use crate::chapters::dal::{
    CLOSE_RTYPE, commit_message, guard_close, stage_close_event, stage_close_row,
};
use crate::chapters::error::ChapterError;
use crate::chapters::types::Chapter;
use crate::compaction::{
    CompactionContext, CompactionReport, plan_chapter_distill, stage_chapter_distill,
};
use crate::ids::EntityId;
use crate::llm::LlmClient;
use crate::store::refs::{RefError, RefHandle, RefName};
use crate::store::{CheckpointInfo, Store, StoreError};

// --- the deterministic close tag (A6) ----------------------------------------------

/// The deterministic close-tag slug: `<chapter-slug>-close`, where the
/// chapter slug is the §1.2 slug segment of the chapter id (A6:
/// re-derived from the `chapter` id domain). The T10 duplicate guard
/// makes chapter ids unique ⇒ the tag slug is unique per chapter ⇒
/// replay-stable. The slug segment already satisfies the §1.2 slug
/// grammar, so the ref name is derivable by construction — the only
/// residual refusal is the native hash-shaped-slug rule, checked by
/// [`guard_tag_slug`] in the read-only guard step.
pub fn close_tag_slug(chapter_id: &EntityId) -> String {
    format!("{}-close", chapter_id.slug())
}

/// The close-tag ref name (`save.tag.<chapter-slug>-close`), grammar-
/// validated. Guard step (a): a pathological chapter slug (40-hex-
/// shaped per the native rule, refs.rs) refuses HERE — read-only,
/// before any write — instead of surfacing post-barrier.
fn guard_tag_slug(chapter_id: &EntityId) -> Result<(), ChapterError> {
    RefName::parse(&format!("save.tag.{}", close_tag_slug(chapter_id)))
        .map_err(|e| ChapterError::Store(StoreError::Ref(e)))?;
    Ok(())
}

/// Ensure the chapter's close tag exists — IDEMPOTENT (A6): resolve
/// first, create only when absent; a re-run over an existing tag
/// returns the existing handle (replay-stable, never a hard failure).
///
/// `at` must anchor the current HEAD (the barrier handle — the
/// pipeline resolves the checkpoint ref immediately after the
/// barrier); `create_tag`'s [`Store::guard_head`] refuses a stale
/// anchor with `NotHead` — that is the P2 adjacency ENFORCEMENT: any
/// committed write between barrier and tag trips it.
///
/// NOTE: the created registry row rides the post-barrier open txn —
/// the caller must follow with a [`Store::commit`] to persist it (the
/// pipeline does). Recovery after a failure between the barrier and
/// the bookkeeping commit: resolve the checkpoint ref, re-enter THIS
/// fn (idempotent — the existing tag wins), then [`Store::commit`];
/// do NOT re-enter [`close_chapter_pipeline`] — the barrier durably
/// committed the closed row, so `guard_close` refuses re-entry with
/// [`ChapterError::ChapterAlreadyClosed`].
pub fn ensure_close_tag(
    store: &Store,
    chapter_id: &EntityId,
    at: &RefHandle,
) -> Result<RefHandle, ChapterError> {
    let slug = close_tag_slug(chapter_id);
    let name = RefName::parse(&format!("save.tag.{slug}"))
        .map_err(|e| ChapterError::Store(StoreError::Ref(e)))?;
    match store.resolve(&name) {
        // Idempotent (A6): the existing handle wins — replay-stable.
        Ok(existing) => Ok(existing),
        Err(StoreError::Ref(RefError::Unknown(_))) => {
            store.create_tag(&slug, at).map_err(ChapterError::from)
        }
        Err(e) => Err(ChapterError::Store(e)),
    }
}

// --- the pipeline (A7/R3) -----------------------------------------------------------

/// The outcome of one successful close pipeline run: the closed
/// chapter row, the barrier checkpoint (identity hashes + ref), the
/// close-tag handle, and the chapter-distill report for the run.
#[derive(Clone, PartialEq, Debug)]
pub struct CloseOutcome {
    /// The closed chapter (id + the fixed `[open_day, close_day]`
    /// range — `close_day` now `Some`).
    pub chapter: Chapter,
    /// The barrier checkpoint: the durable commit pointer, the
    /// identity-bearing content hashes, and the pass's checkpoint
    /// ref name (§9.2).
    pub checkpoint: CheckpointInfo,
    /// The close-tag handle (`save.tag.<chapter-slug>-close`) —
    /// idempotent (A6); re-runs return the existing handle.
    pub tag: RefHandle,
    /// The chapter-distill report for this run (counts + watermark;
    /// all-zero on the P1 empty-material no-op).
    pub report: CompactionReport,
}

/// The chapter-close pipeline (A7/R3) — caller-driven driver over the
/// pure steps; staging order pinned by tests/chapter_close.rs:
///
/// 1. guards (read-only): exists + open + valid range + tag-slug
///    derivable;
/// 2. plan (zero writes): [`plan_chapter_distill`] over the
///    `[open_day, close_day]` day-INCLUSIVE window — model call
///    first, D-4 hash gate; failure ⇒ nothing written, nothing to
///    abort;
/// 3. stage (ONE txn): the chapters row UPDATE + the ONE
///    `chapter.close` chronicle event (T10 shape verbatim) + the
///    tier-3 distillate ([`stage_chapter_distill`]; Noop/Skipped
///    stage nothing); failure ⇒ `Store::abort` ⇒ nothing commits;
/// 4. barrier: [`Store::checkpoint`] commits everything staged in 3
///    with the T10 close commit-message format — the commit now
///    carries the COMPLETE close state;
/// 5. tag (adjacent — P2): [`ensure_close_tag`] anchored at the
///    barrier, idempotent; then ONE post-tag bookkeeping commit
///    persists the ref registry rows (post-tag writes are P2-safe).
///
/// This fn is the manual-close entry (skips detection — §2.3); the
/// approval-confirmed close re-enters the SAME fn. The caller owns
/// the [`CompactionContext`] (pass id, day, id allocator) and the
/// [`LlmClient`]; nothing here schedules or spawns (A5).
pub async fn close_chapter_pipeline(
    store: &Store,
    chapter_id: &EntityId,
    close_day: i64,
    pass_id: &str,
    step_seq: usize,
    client: &LlmClient,
    ctx: &mut CompactionContext<'_>,
) -> Result<CloseOutcome, ChapterError> {
    // (1) Guards — read-only, zero writes (A4-iii unknown, A4-i
    // already-closed, A2 range; + the tag-slug derivability check).
    let current = guard_close(store, chapter_id, close_day)?;
    guard_tag_slug(chapter_id)?;

    // (2) Plan — zero writes over the day-INCLUSIVE window
    // (chapter_range semantics: both bounds IN). Model failure here
    // surfaces BEFORE the txn opens — nothing to abort (R3 pin 6).
    let plan = plan_chapter_distill(ctx, client, current.open_day, close_day)
        .await
        .map_err(ChapterError::from)?;

    // (3) Stage — ONE txn: row UPDATE + close event + distillate.
    store.begin()?;
    let staged = stage_close_row(store, chapter_id, close_day)
        .and_then(|()| {
            stage_close_event(
                store,
                chapter_id,
                current.open_day,
                close_day,
                pass_id,
                step_seq,
            )
        })
        .and_then(|()| stage_chapter_distill(ctx, plan).map_err(ChapterError::from));
    let report = match staged {
        Ok(report) => report,
        Err(e) => {
            let _ = store.abort();
            return Err(e);
        }
    };

    // (4) Barrier — commit everything staged in (3). The T10
    // close commit-message format (dal::commit_message), so the
    // barrier commit is indistinguishable from a T10 lifecycle
    // commit to any consumer that reads commit messages.
    let message = commit_message(CLOSE_RTYPE, chapter_id, pass_id, step_seq);
    let checkpoint = match store.checkpoint(pass_id, &message) {
        Ok(cp) => cp,
        Err(e) => {
            // Post-barrier hygiene: never leave an un-aborted txn on
            // the connection. The barrier commit, if it landed, is
            // already durable and complete (R3); aborting only clears
            // any fresh open txn (best-effort, mirrors story.rs).
            let _ = store.abort();
            return Err(ChapterError::Store(e));
        }
    };

    // (5) Tag — adjacent to the barrier (P2: NOTHING committed
    // between (4) and here; `create_tag`'s guard_head enforces it —
    // a stale anchor trips NotHead). Idempotent (A6).
    let at = match store.resolve(&checkpoint.ref_name) {
        Ok(at) => at,
        Err(e) => {
            let _ = store.abort();
            return Err(ChapterError::Store(e));
        }
    };
    let tag = match ensure_close_tag(store, chapter_id, &at) {
        Ok(tag) => tag,
        Err(e) => {
            let _ = store.abort();
            return Err(e);
        }
    };

    // Post-tag bookkeeping commit: persists the checkpoint ref + tag
    // registry rows (they ride the post-barrier open txn — without
    // this commit they are lost on drop). P2-safe: after the tag,
    // so the barrier→tag adjacency holds; the tag keeps its anchor.
    if let Err(e) = store.commit(&format!("tag {} {pass_id}#{step_seq}", tag.name.as_str())) {
        let _ = store.abort();
        return Err(ChapterError::Store(e));
    }

    Ok(CloseOutcome {
        chapter: Chapter {
            chapter_id: chapter_id.clone(),
            open_day: current.open_day,
            close_day: Some(close_day),
        },
        checkpoint,
        tag,
        report,
    })
}
