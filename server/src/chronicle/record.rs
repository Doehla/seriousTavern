//! [`ChronicleRecord`] (§1.5): the record type, its derived id and
//! validation, and the row conversions (the structs supporting code).

use super::error::ChronicleError;
use super::provenance::{Provenance, provenance_to_text};
use crate::ids::EntityId;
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
    /// Event kind; open, extensible by registration (validated by the
    /// relaxed rtype grammar — [`valid_rtype`], 0008-T2-R1).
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
///
/// The ONE derivation (0016-T4): record/append/rebuild derive over
/// [`ChronicleRecord`] fields, and the simulation row-id sites derive
/// over raw addressing pairs — all through this fn (the step segment is
/// generic over `Display` so usize and i64 holders format identically).
pub fn record_id(pass_id: &str, step_seq: impl std::fmt::Display) -> String {
    format!("{}#{}", pass_id, step_seq)
}

/// §1.2 word-segment grammar (`^[a-z][a-z0-9_]*$`) — mirrors the store's
/// ident guard (`valid_ident` in `store/mod.rs`). Scope segments must
/// satisfy it; rtypes have their own relaxed grammar (see
/// [`valid_rtype`], 0008-T2-R1).
fn valid_segment(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The rtype grammar (0008-T2-R1): a bare word segment OR exactly one
/// dot separating two word segments —
/// `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)?$`.
///
/// Ruling (recorded verbatim): the chronicle rtype validation
/// over-applies the §1.2 entity-id word-segment grammar to a field
/// §1.5 governs separately: §1.5 L219-220 defines `type` as "event
/// kind, extensible by registration" with no §1.2 constraint (and
/// §1.5 L217-218 explicitly frees chronicle record ids from the §1.2
/// grammar); §1.2 L94-95's grammar governs ENTITY IDs; §5.2
/// L857-858 mandates the registered type `thread.progress` (dotted).
/// Previously-valid rtypes stay valid (additive, zero removals); the
/// scope field keeps the strict [`valid_segment`] grammar; there is no
/// type registry (0008-D4 stands: grammar-only).
fn valid_rtype(name: &str) -> bool {
    match name.split_once('.') {
        // A bare word segment: the pre-relaxation grammar.
        None => valid_segment(name),
        // Exactly one dot: both halves must be word segments.
        // `split_once` splits at the FIRST dot, so a second dot
        // (`a..b`, `a.b.c`) or an empty segment (leading/trailing
        // dot, as in `.a` / `a.`) leaves a malformed half that
        // `valid_segment` refuses — including a dot-in-slug half
        // like `-b` in `a.-b`.
        Some((first, second)) => valid_segment(first) && valid_segment(second),
    }
}

/// Validate a record before it becomes an effect or a row (§2.2): scope
/// must be a §1.2 word segment ([`valid_segment`]) OR a valid §1.2
/// entity id (0010-T7-A12 — additive: §1.5 L216-217 / §3.3 L400-405
/// make the field carry `scope.*` scope-instance ids, which the old
/// single-segment grammar made unrepresentable; previously-valid values
/// stay valid), and rtype the relaxed rtype grammar ([`valid_rtype`],
/// 0008-T2-R1 — a bare word segment or exactly one dot separating two
/// word segments, admitting §5.2 L857-858's registered
/// `thread.progress`); the payload must serialize to TEXT.
/// visibility/provenance are typed enums — unrepresentable when invalid
/// (OQ-6); their TEXT forms parse via
/// [`Visibility::parse`]/[`Provenance::parse`].
pub(super) fn validate(record: &ChronicleRecord) -> Result<(), ChronicleError> {
    if !valid_segment(&record.scope) && EntityId::parse(&record.scope).is_err() {
        return Err(ChronicleError::InvalidScope {
            value: record.scope.clone(),
        });
    }
    if !valid_rtype(&record.rtype) {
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
        "id": record_id(&record.pass_id, record.step_seq),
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
/// below depends on it) — the single source is the shared schema
/// module's `CHRONICLE_COLUMNS` (beside `BOOTSTRAP_DDL`, 0016-T3).
pub(super) const SELECT_COLUMNS: &str = serious_tavern_shared::schema::CHRONICLE_COLUMNS;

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
