//! Embedding write-path + backfill (§6.4:1232-1236, D-7/D-8): pure
//! planning gated by content hash, a caller-driven async orchestrator
//! (`client.embed` → `put_embedding` in the caller's staged txn — A2),
//! and the idempotent scheduled-by-caller backfill.

use crate::campaign::sha256_hex;
use crate::llm::{LlmClient, Role};
use crate::memory::{UnitKind, embedding_unchanged, put_embedding, set_salience};
use crate::store::Store;

use super::error::RecallError;
use super::salience::salience_for;
use super::types::BackfillReport;

/// One unit awaiting embedding on the write path: the `(kind, id)`
/// reference plus the content text to embed. The caller owns unit
/// selection (no scheduler in the repo — D-8).
#[derive(Clone, Debug)]
pub struct EmbedUnit<'a> {
    /// Which memory table the unit lives in.
    pub kind: UnitKind,
    /// The unit id within that kind.
    pub id: &'a str,
    /// Content text to embed (hashed for the idempotency gate).
    pub text: &'a str,
}

/// One planned embedding write (pure output of
/// [`plan_embedding_writes`]): the job the orchestrator executes.
#[derive(Clone, Debug)]
pub struct EmbedJob {
    /// Which memory table the unit lives in.
    pub kind: UnitKind,
    /// The unit id within that kind.
    pub id: String,
    /// `sha256_hex(text)` — the idempotency gate (dal.rs:288).
    pub content_hash: String,
    /// Content text to hand the embedding model.
    pub text: String,
}

/// PURE planning core (D-7): per unit, `sha256_hex` the content text
/// and skip when the stored row's `content_hash` matches
/// ([`embedding_unchanged`](crate::memory::embedding_unchanged),
/// dal.rs:288) ⇒ idempotent by content hash. Returns the jobs to run.
pub fn plan_embedding_writes(
    store: &Store,
    units: &[EmbedUnit<'_>],
) -> Result<Vec<EmbedJob>, RecallError> {
    let mut jobs = Vec::new();
    for unit in units {
        let content_hash = sha256_hex(unit.text.as_bytes());
        if embedding_unchanged(store, unit.kind.clone(), unit.id, &content_hash)? {
            continue; // unchanged ⇒ skip (idempotency gate, D-7/test 3)
        }
        jobs.push(EmbedJob {
            kind: unit.kind.clone(),
            id: unit.id.to_string(),
            content_hash,
            text: unit.text.to_string(),
        });
    }
    Ok(jobs)
}

/// Async orchestrator (D-7): CALLER-driven, not a scheduler. Per job:
/// `client.embed(Role::Embedding, text)` (A1 ruling — keep riding the
/// embedding role profile; no sixth role) then `put_embedding` — a
/// direct `&Store` write inside the caller's staged txn (A2; T3
/// pattern). Returns the jobs written, in order (backfill recomputes
/// salience for exactly these).
pub async fn run_embedding_writes(
    store: &Store,
    client: &LlmClient,
    jobs: Vec<EmbedJob>,
) -> Result<Vec<EmbedJob>, RecallError> {
    let mut written = Vec::new();
    for job in jobs {
        let vector = client.embed(Role::Embedding, &job.text).await?;
        put_embedding(store, job.kind.clone(), &job.id, &job.content_hash, &vector)?;
        written.push(job);
    }
    Ok(written)
}

/// Backfill (D-8): scheduled-by-caller re-embedding pass. Per unit:
/// unchanged ⇒ skip (counted); else embed + store; then recompute
/// salience for touched units (D-3 recompute = the same pure fn,
/// AC5). Idempotent by content hash — a second run over unchanged
/// units reports `embedded: 0` with identical stored rows (test 3).
pub async fn backfill(
    store: &Store,
    client: &LlmClient,
    units: &[EmbedUnit<'_>],
    current_day: i64,
) -> Result<BackfillReport, RecallError> {
    let jobs = plan_embedding_writes(store, units)?;
    let skipped = units.len().saturating_sub(jobs.len());
    let touched = run_embedding_writes(store, client, jobs).await?;
    let mut salience_updated = 0;
    for job in &touched {
        let score = salience_for(store, job.kind.clone(), &job.id, current_day)?;
        set_salience(store, job.kind.clone(), &job.id, score, current_day)?;
        salience_updated += 1;
    }
    Ok(BackfillReport {
        embedded: touched.len(),
        skipped,
        salience_updated,
    })
}
