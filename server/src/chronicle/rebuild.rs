//! Rebuild (§5.4): divergent-range detection and rebuild from the
//! journal sidecar.

use std::collections::HashSet;

use crate::store::{CheckpointInfo, Store, StoreError, StoreWrite, WriteOp};
use doltlite::Value;

use super::error::ChronicleError;
use super::record::{
    ChronicleRecord, SELECT_COLUMNS, record_id, record_row, row_to_record, validate,
};

// --- rebuild (§5.4) ------------------------------------------------------------------

/// Outcome of a [`rebuild`]: how many rows were replayed and the identity
/// hash of the rebuilt table (content hashes are replay identity, §4 —
/// never DoltLite commit hashes).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RebuildReport {
    /// Rows replayed (the divergent-range size).
    pub divergent_count: usize,
    /// `table_content_hash("chronicle", head)` AFTER the rebuild commit.
    pub content_hash: String,
}

/// Resolve the pass id a checkpoint belongs to, from the ref registry
/// (authoritative for ref metadata). The checkpoint ref name alone does
/// not carry it (the slug is derived, not the raw id).
fn checkpoint_pass_id(
    store: &Store,
    checkpoint: &CheckpointInfo,
) -> Result<String, ChronicleError> {
    let rows = store.query(
        "SELECT pass_id FROM save_refs WHERE name = ?",
        &[Value::Text(checkpoint.ref_name.as_str().to_string())],
    )?;
    let row = rows.first().ok_or_else(|| {
        ChronicleError::Store(StoreError::Sql(format!(
            "checkpoint ref `{}` not in registry",
            checkpoint.ref_name.as_str()
        )))
    })?;
    row.get(0)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            ChronicleError::Store(StoreError::Sql(format!(
                "checkpoint ref `{}` carries no pass_id",
                checkpoint.ref_name.as_str()
            )))
        })
}

/// The ordered chronicle tail strictly after a checkpoint's position
/// (§5.4 step 1) — fetched BEFORE any rewind so the divergent records can
/// serve as the replay source. Ordering is total and reproducible:
/// `(pass_id, step_seq)` (the checkpoint is a pass-end barrier, so its own
/// pass's rows are all at or before it; pass ids are ordered by append
/// order, §4).
pub fn divergent_range(
    store: &Store,
    checkpoint: &CheckpointInfo,
) -> Result<Vec<ChronicleRecord>, ChronicleError> {
    let pass_id = checkpoint_pass_id(store, checkpoint)?;
    let sql = format!(
        "SELECT {SELECT_COLUMNS} FROM chronicle WHERE pass_id > ? \
         ORDER BY pass_id, step_seq"
    );
    let rows = store.query(&sql, &[Value::Text(pass_id)])?;
    rows.iter().map(row_to_record).collect()
}

/// Rebuild the chronicle from a checkpoint plus the caller-supplied
/// divergent events (OQ-8: rebuild does not read events itself; the caller
/// supplies them from the journal sidecar or from [`divergent_range`]).
///
/// Algorithm (§5.4, deterministic, single-writer):
///
/// 1. validate every event up front (fail before touching state);
/// 2. [`Store::rewind`] to the checkpoint ref — discards divergent rows
///    from the working view (sanctioned truncation of abandoned state);
/// 3. re-insert the events in order inside one begin/apply/commit unit —
///    ids are identical (deterministic derivation), payloads byte-identical
///    (serialization is deterministic), so the table becomes content-equal
///    to the committed state + replay;
/// 4. return the post-rebuild `table_content_hash` — the caller compares it
///    against the expected identity hash.
pub fn rebuild(
    store: &Store,
    checkpoint: &CheckpointInfo,
    events: Vec<ChronicleRecord>,
) -> Result<RebuildReport, ChronicleError> {
    // Step 1: validate before any state change; a bad event must not leave
    // the store rewound-and-half-replayed. Also pre-check duplicate derived
    // ids WITHIN the batch (OQ-5: a same-batch collision would fail its
    // INSERT mid-loop after the rewind — caught here instead).
    let mut seen: HashSet<String> = HashSet::new();
    for record in &events {
        validate(record)?;
        if !seen.insert(record_id(&record.pass_id, record.step_seq)) {
            return Err(ChronicleError::DuplicateId {
                id: record_id(&record.pass_id, record.step_seq),
            });
        }
    }
    let pass_id = checkpoint_pass_id(store, checkpoint)?;
    // Step 2: rewind (precondition: no open transaction — none is open here).
    store.rewind(&checkpoint.ref_name)?;
    // Step 3: one begin/apply/commit unit. Any failure inside the unit
    // aborts first so the store is never left with an open transaction
    // (a leaked BEGIN would break the next pass and could stage partial
    // replay rows at a later barrier).
    store.begin()?;
    for record in &events {
        if let Err(e) = store.apply_write(&StoreWrite {
            table: "chronicle".to_string(),
            op: WriteOp::Insert,
            row: record_row(record),
        }) {
            let _ = store.abort();
            return Err(e.into());
        }
    }
    // Commit barrier. `checkpoint` with the ORIGINAL pass id reuses the
    // existing ref (ensure_checkpoint is idempotent) and refreshes its
    // content hashes — value-neutral here: the rebuilt content is
    // content-equal to the pre-divergence committed state plus replay.
    if let Err(e) = store.checkpoint(&pass_id, "chronicle rebuild") {
        let _ = store.abort();
        return Err(e.into());
    }
    // Step 4: identity hash of the rebuilt table at the new head.
    let content_hash = store.table_content_hash("chronicle", "HEAD")?;
    Ok(RebuildReport {
        divergent_count: events.len(),
        content_hash,
    })
}
