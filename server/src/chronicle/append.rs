//! Append path (§9.2): chronicle rows ride the shipped effect surface —
//! [`append_effect`] emits a store-write effect so rows commit
//! atomically with the rest of the pass; [`append`] is the direct
//! convenience for non-flow callers and tests.

use crate::flow::Effect;
use crate::store::{Store, StoreWrite, WriteOp};
use doltlite::Value;

use super::error::ChronicleError;
use super::record::{ChronicleRecord, record_id, record_row, validate};

// --- append -----------------------------------------------------------------------

/// The `Effect::StoreWrite` payload for a record (OQ-3: chronicle appends
/// ride the shipped effect surface — `{table, op, row}`, the exact shape
/// [`crate::store::executor`] routes). Validation runs first: an invalid
/// record yields [`ChronicleError`] and NO effect is emitted (§2.2).
pub fn append_effect(record: &ChronicleRecord) -> Result<Effect, ChronicleError> {
    validate(record)?;
    Ok(Effect::StoreWrite(serde_json::json!({
        "table": "chronicle",
        "op": "insert",
        "row": record_row(record),
    })))
}

/// Direct convenience append for non-flow callers and tests: one
/// self-contained [`Store::apply_write`] (a single statement is its own
/// atomic unit). The row lands in the working view immediately and joins
/// the next checkpoint barrier like any other write (§5.1).
///
/// OQ-5: a duplicate `(pass_id, step_seq)` — i.e. derived id — is a hard
/// error; the pre-check is race-free under the single-writer store contract.
pub fn append(store: &Store, record: &ChronicleRecord) -> Result<(), ChronicleError> {
    validate(record)?;
    let id = record_id(&record.pass_id, record.step_seq);
    let existing = store.query(
        "SELECT id FROM chronicle WHERE id = ?",
        &[Value::Text(id.clone())],
    )?;
    if !existing.is_empty() {
        return Err(ChronicleError::DuplicateId { id });
    }
    store.apply_write(&StoreWrite {
        table: "chronicle".to_string(),
        op: WriteOp::Insert,
        row: record_row(record),
    })?;
    Ok(())
}
