//! [`ChronicleRecord`] (§1.5): the record type, its derived id and
//! validation, and the row conversions (the structs supporting code).

use super::error::ChronicleError;
use super::provenance::{Provenance, provenance_to_text};
use crate::store::StoreError;
use crate::visibility::Visibility;

// --- record ----------------------------------------------------------------------

/// One chronicle record (§1.5). Constructed as a plain struct value; the
/// append paths validate it before any effect or row is emitted (§2.2).
#[derive(Clone, PartialEq, Debug)]
pub struct ChronicleRecord {
    /// Caller-supplied pass identity (§9.1).
    pub pass_id: String,
    /// 0-based step index within the pass.
    pub step_seq: usize,
    /// In-game day from the caller's simulation calendar (OQ-7).
    pub day: i64,
    /// §1.2 scope grammar segment.
    pub scope: String,
    /// Event kind; open, extensible by registration (validated by grammar).
    pub rtype: String,
    /// The change itself; stored as one serialized JSON TEXT value.
    pub payload: serde_json::Value,
    /// Who may see it (§1.6).
    pub visibility: Visibility,
    /// Where it came from (§1.5).
    pub provenance: Provenance,
}

/// Canonical record id (OQ-1): `{pass_id}#{step_seq}`. `#` is safe because
/// pass ids are validated upstream and the separator cannot appear in a
/// validated id; the PK enforces `(pass_id, step_seq)` pair uniqueness.
pub(super) fn record_id(record: &ChronicleRecord) -> String {
    format!("{}#{}", record.pass_id, record.step_seq)
}

/// §1.2 word-segment grammar (`^[a-z][a-z0-9_]*$`) — mirrors the store's
/// ident guard (`valid_ident` in `store/mod.rs`), the same grammar scope and
/// type segments must satisfy.
fn valid_segment(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Validate a record before it becomes an effect or a row (§2.2): scope/type
/// must satisfy the §1.2 grammar; the payload must serialize to TEXT.
/// visibility/provenance are typed enums — unrepresentable when invalid
/// (OQ-6); their TEXT forms parse via [`Visibility::parse`]/
/// [`Provenance::parse`].
pub(super) fn validate(record: &ChronicleRecord) -> Result<(), ChronicleError> {
    if !valid_segment(&record.scope) {
        return Err(ChronicleError::InvalidScope {
            value: record.scope.clone(),
        });
    }
    if !valid_segment(&record.rtype) {
        return Err(ChronicleError::InvalidType {
            value: record.rtype.clone(),
        });
    }
    serde_json::to_string(&record.payload)
        .map_err(|e| ChronicleError::PayloadSerialization(e.to_string()))?;
    Ok(())
}

/// The chronicle row for a record: every column scalar (Phase-1 rows stay
/// scalar — `payload` rides in as one serialized JSON TEXT value, §2.2).
/// Column order matches the `chronicle` DDL; `id` is the derived OQ-1 key.
pub(super) fn record_row(record: &ChronicleRecord) -> serde_json::Value {
    serde_json::json!({
        "id": record_id(record),
        "pass_id": record.pass_id,
        "step_seq": record.step_seq,
        "day": record.day,
        "scope": record.scope,
        "type": record.rtype,
        "payload": serde_json::to_string(&record.payload)
            .expect("payload pre-validated by validate()"),
        "visibility": record.visibility.as_text(),
        "provenance": provenance_to_text(record.provenance),
    })
}

/// SELECT column order for every chronicle read (fixed; the row mapper
/// below depends on it).
pub(super) const SELECT_COLUMNS: &str =
    "id, pass_id, step_seq, day, scope, type, payload, visibility, provenance";

/// Map one SELECT row (in [`SELECT_COLUMNS`] order) back into a record.
/// Unknown visibility/provenance TEXT is a strict error (OQ-6); the payload
/// TEXT must parse as JSON.
pub(super) fn row_to_record(row: &doltlite::Row) -> Result<ChronicleRecord, ChronicleError> {
    let text = |idx: usize| -> Result<String, ChronicleError> {
        row.get(idx)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| {
                ChronicleError::Store(StoreError::Sql(format!(
                    "chronicle row: expected text column #{idx}"
                )))
            })
    };
    let int = |idx: usize| -> Result<i64, ChronicleError> {
        row.get(idx).and_then(|v| v.as_i64()).ok_or_else(|| {
            ChronicleError::Store(StoreError::Sql(format!(
                "chronicle row: expected integer column #{idx}"
            )))
        })
    };
    let pass_id = text(1)?;
    let step_seq = usize::try_from(int(2)?)
        .map_err(|_| ChronicleError::Store(StoreError::Sql("negative step_seq".to_string())))?;
    let payload_text = text(6)?;
    let payload: serde_json::Value = serde_json::from_str(&payload_text)
        .map_err(|e| ChronicleError::Store(StoreError::Sql(format!("payload is not JSON: {e}"))))?;
    // OQ-6 strictness: unknown visibility TEXT is a hard error here (the
    // shared parse is Option-only; chronicle owns the strictness).
    let visibility_text = text(7)?;
    let visibility =
        Visibility::parse(&visibility_text).ok_or(ChronicleError::InvalidVisibility {
            value: visibility_text,
        })?;
    Ok(ChronicleRecord {
        pass_id,
        step_seq,
        day: int(3)?,
        scope: text(4)?,
        rtype: text(5)?,
        payload,
        visibility,
        provenance: Provenance::parse(&text(8)?)?,
    })
}
