//! Write effects (§9.2): [`WriteOp`]/[`StoreWrite`] row effects, the
//! row-value conversions, and the small guards the store leans on
//! ([`CheckpointInfo`] included).

use crate::store::refs::RefName;
use doltlite::Value;
use std::collections::BTreeMap;

use super::errors::StoreError;

// --- writes --------------------------------------------------------------------

/// Row effect kind (Phase 1): `update` is expressed as delete+insert (OQ-5).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WriteOp {
    /// Insert the row.
    Insert,
    /// Delete every column-matching row (full-row match on the provided
    /// row, NULL-safe).
    Delete,
}

/// One staged row effect. Payload shape for `Effect::StoreWrite` (OQ-5):
/// `{table, op, row}` with `op ∈ {"insert", "delete"}`; T4 chronicle appends
/// use this shape.
#[derive(Clone, PartialEq, Debug)]
pub struct StoreWrite {
    /// Target table (identifier-validated).
    pub table: String,
    /// Insert or delete.
    pub op: WriteOp,
    /// Row as a JSON object; keys are column names (identifier-validated).
    pub row: serde_json::Value,
}

/// Convert a JSON scalar to a DoltLite `Value`. Nested objects/arrays are
/// refused (Phase 1 payloads stay scalar).
pub(super) fn json_to_value(v: &serde_json::Value) -> Result<Value, StoreError> {
    match v {
        serde_json::Value::Null => Ok(Value::Null),
        serde_json::Value::Bool(b) => Ok(Value::Integer(i64::from(*b))),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Value::Integer(i))
            } else if let Some(f) = n.as_f64() {
                Ok(Value::Real(f))
            } else {
                Err(StoreError::Sql("unrepresentable JSON number".to_string()))
            }
        }
        serde_json::Value::String(s) => Ok(Value::Text(s.clone())),
        other => Err(StoreError::Sql(format!(
            "unsupported JSON value in row: {other}"
        ))),
    }
}

/// Identifier validation: table/column names must satisfy the §1.2 word-segment
/// grammar (`^[a-z][a-z0-9_]*$`) — they are interpolated into SQL, so this is
/// also the injection guard.
pub(super) fn valid_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// True for DoltLite engine hashes: exactly 40 lowercase hex characters.
/// Used to keep registry-sourced values interpolation-safe (N-4 guard).
pub(super) fn is_engine_hash(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Extract a required TEXT column at `idx` from a row (doltlite `Row::get`
/// returns `Option<&Value>` — no error channel of its own).
pub(super) fn text_at(row: &doltlite::Row, idx: usize) -> Result<String, StoreError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| StoreError::Sql(format!("expected text column #{idx}")))
}

/// What a checkpoint barrier produced (§9.2): the opaque commit pointer, the
/// identity-bearing content hashes, and the checkpoint ref name.
#[derive(Clone, PartialEq, Debug)]
pub struct CheckpointInfo {
    /// DoltLite commit hash — an opaque pointer for ref bookkeeping only,
    /// NEVER replay identity (§4).
    pub commit_hash: String,
    /// table → `dolt_hashof_table(table, commit rev)` at the barrier.
    pub content_hashes: BTreeMap<String, String>,
    /// The pass's checkpoint ref (`save.checkpoint.<derived>`).
    pub ref_name: RefName,
}
