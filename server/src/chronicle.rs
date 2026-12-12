//! Chronicle: the §1.5 event log — append-only record of what happened in
//! the simulation, one row per `(pass_id, step_seq)` step effect.
//!
//! # Model (design doc `docs/tasks/t4-design.md`)
//!
//! * [`ChronicleRecord`] carries the §1.5 fields; `id` is derived, never
//!   caller-supplied: `{pass_id}#{step_seq}` (OQ-1). The TEXT PK enforces
//!   pair uniqueness, which is what makes replay idempotent and determinism
//!   checkable.
//! * Appends ride the shipped effect surface: [`append_effect`] emits an
//!   [`Effect::StoreWrite`] (`{table, op, row}` — the shape the store
//!   executor already routes), so chronicle rows commit atomically with
//!   every other store write of the same pass (§9.2 stage-then-commit).
//!   [`append`] is the direct convenience for non-flow callers and tests.
//! * Recall queries go through the `(day, scope, type)` index (OQ-2);
//!   history/rebuild walks are served by the PK.
//! * No wall-clock anywhere (OQ-7): `day` is caller-supplied from the
//!   simulation calendar. Replay identity keys on content hashes, never
//!   DoltLite commit hashes (§4/§9.2).
//!
//! Single-writer: one [`Store`] at a time, mirroring the store contract.

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::flow::Effect;
use crate::store::{CheckpointInfo, Store, StoreError, StoreWrite, WriteOp};
use doltlite::Value;

// --- enums (OQ-6: strict typed enums with serde) --------------------------------

// Visibility is cross-cutting (§1.6, T5 OQ-1): the shared module owns the
// type and chronicle re-exports it, so T4's API is unchanged. Strictness
// lives HERE — the shared `parse` is error-free (Option); every chronicle
// read path maps `None` to `InvalidVisibility` (OQ-6 unchanged).
pub use crate::visibility::Visibility;

/// Event provenance (§1.5): where a record came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provenance {
    /// Directly observed in play.
    Observed,
    /// Produced by simulation.
    Simulated,
    /// Written by an author.
    Authored,
}

impl Provenance {
    /// Parse the stored TEXT form; unknown strings are a [`ChronicleError`].
    pub fn parse(raw: &str) -> Result<Provenance, ChronicleError> {
        // The stored TEXT is the bare lowercase form (see
        // `provenance_to_text`) — not JSON-quoted.
        match raw {
            "observed" => Ok(Provenance::Observed),
            "simulated" => Ok(Provenance::Simulated),
            "authored" => Ok(Provenance::Authored),
            _ => Err(ChronicleError::InvalidProvenance {
                value: raw.to_string(),
            }),
        }
    }
}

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
fn record_id(record: &ChronicleRecord) -> String {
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
fn validate(record: &ChronicleRecord) -> Result<(), ChronicleError> {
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
// --- errors ----------------------------------------------------------------------

/// Chronicle-layer failures, hand-rolled (store convention; no thiserror).
#[derive(Debug)]
pub enum ChronicleError {
    /// `scope` violates the §1.2 word-segment grammar.
    InvalidScope { value: String },
    /// `type` violates the §1.2 word-segment grammar.
    InvalidType { value: String },
    /// `visibility` TEXT is not a known [`Visibility`] (OQ-6 strictness).
    InvalidVisibility { value: String },
    /// `provenance` TEXT is not a known [`Provenance`] (OQ-6 strictness).
    InvalidProvenance { value: String },
    /// Payload does not serialize to a TEXT column value.
    PayloadSerialization(String),
    /// Duplicate `(pass_id, step_seq)` (OQ-5): a duplicate id means the
    /// caller replayed without rewinding — a bug worth surfacing.
    DuplicateId { id: String },
    /// Store-layer failure (SQL/engine/io), message preserved.
    Store(StoreError),
}

impl fmt::Display for ChronicleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChronicleError::InvalidScope { value } => {
                write!(f, "invalid scope `{value}` (grammar: [a-z][a-z0-9_]*)")
            }
            ChronicleError::InvalidType { value } => {
                write!(f, "invalid type `{value}` (grammar: [a-z][a-z0-9_]*)")
            }
            ChronicleError::InvalidVisibility { value } => {
                write!(f, "unknown visibility `{value}`")
            }
            ChronicleError::InvalidProvenance { value } => {
                write!(f, "unknown provenance `{value}`")
            }
            ChronicleError::PayloadSerialization(e) => {
                write!(f, "payload does not serialize: {e}")
            }
            ChronicleError::DuplicateId { id } => {
                write!(
                    f,
                    "duplicate chronicle id `{id}` (OQ-5: replay without rewind?)"
                )
            }
            ChronicleError::Store(e) => write!(f, "store error: {e}"),
        }
    }
}

impl std::error::Error for ChronicleError {}

impl From<StoreError> for ChronicleError {
    fn from(e: StoreError) -> Self {
        ChronicleError::Store(e)
    }
}

// --- row conversion ---------------------------------------------------------------

/// TEXT form of a [`Provenance`] (matches the serde lowercase rename).
fn provenance_to_text(p: Provenance) -> &'static str {
    match p {
        Provenance::Observed => "observed",
        Provenance::Simulated => "simulated",
        Provenance::Authored => "authored",
    }
}

/// The chronicle row for a record: every column scalar (Phase-1 rows stay
/// scalar — `payload` rides in as one serialized JSON TEXT value, §2.2).
/// Column order matches the `chronicle` DDL; `id` is the derived OQ-1 key.
fn record_row(record: &ChronicleRecord) -> serde_json::Value {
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
const SELECT_COLUMNS: &str =
    "id, pass_id, step_seq, day, scope, type, payload, visibility, provenance";

/// Map one SELECT row (in [`SELECT_COLUMNS`] order) back into a record.
/// Unknown visibility/provenance TEXT is a strict error (OQ-6); the payload
/// TEXT must parse as JSON.
fn row_to_record(row: &doltlite::Row) -> Result<ChronicleRecord, ChronicleError> {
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

// --- filters ----------------------------------------------------------------------

/// Recall filter for [`query`]: every field optional; provided fields are
/// ANDed into the WHERE clause over the indexed `(day, scope, type)` columns
/// (OQ-2). Empty filter = whole table (in recall order).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RecordFilter {
    /// Exact day match.
    pub day: Option<i64>,
    /// Exact scope match (§1.2 segment).
    pub scope: Option<&'static str>,
    /// Exact event-type match (open vocabulary, §1.5).
    pub rtype: Option<&'static str>,
    /// Audience ceiling (T5 OQ-2): a record is returned iff its tag is
    /// visible to this audience (`Visibility::visible_to_audience` —
    /// `record.visibility >= audience` under the `Gm < Player` order).
    /// Player audience sees player-facing records only; GM sees all;
    /// `None` = no visibility filtering (whole table, pre-T5 behavior).
    pub visibility: Option<Visibility>,
}

impl RecordFilter {
    /// Build the parameterized WHERE clause + bound params for the filter.
    /// Column names are literals (no interpolation); values bind safely.
    fn where_clause(&self) -> (String, Vec<Value>) {
        let mut conds = Vec::new();
        let mut params = Vec::new();
        if let Some(day) = self.day {
            conds.push("day = ?".to_string());
            params.push(Value::Integer(day));
        }
        if let Some(scope) = self.scope {
            conds.push("scope = ?".to_string());
            params.push(Value::Text(scope.to_string()));
        }
        if let Some(rtype) = self.rtype {
            conds.push("type = ?".to_string());
            params.push(Value::Text(rtype.to_string()));
        }
        if let Some(audience) = self.visibility {
            // Audience ceiling: return records at least as public as the
            // audience. `visibility >= ?` mirrors the Rust-side predicate
            // (`Visibility::visible_to_audience`) exactly.
            conds.push("visibility >= ?".to_string());
            params.push(Value::Text(audience.as_text().to_string()));
        }
        let clause = if conds.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conds.join(" AND "))
        };
        (clause, params)
    }
}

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
    let id = record_id(record);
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

// --- query / history ----------------------------------------------------------------

/// Recall over the indexed `(day, scope, type)` columns (OQ-2): provided
/// filter fields are ANDed; results ordered by `(day, pass_id, step_seq)`;
/// `limit` caps recall size.
pub fn query(
    store: &Store,
    filter: &RecordFilter,
    limit: Option<usize>,
) -> Result<Vec<ChronicleRecord>, ChronicleError> {
    let (clause, mut params) = filter.where_clause();
    let mut sql =
        format!("SELECT {SELECT_COLUMNS} FROM chronicle{clause} ORDER BY day, pass_id, step_seq");
    if let Some(limit) = limit {
        sql.push_str(" LIMIT ?");
        params.push(Value::Integer(limit as i64));
    }
    let rows = store.query(&sql, &params)?;
    rows.iter().map(row_to_record).collect()
}

/// Audit-trail walk in PK order `(pass_id, step_seq)` (append order == PK
/// order under the OQ-1 id derivation). `from_pass` yields "everything
/// after this point" — rows strictly after the given `(pass_id, step_seq)`.
pub fn history(
    store: &Store,
    from_pass: Option<(&str, usize)>,
    limit: Option<usize>,
) -> Result<Vec<ChronicleRecord>, ChronicleError> {
    let (clause, mut params) = match from_pass {
        Some((pass_id, step_seq)) => (
            " WHERE pass_id > ? OR (pass_id = ? AND step_seq > ?)".to_string(),
            vec![
                Value::Text(pass_id.to_string()),
                Value::Text(pass_id.to_string()),
                Value::Integer(step_seq as i64),
            ],
        ),
        None => (String::new(), Vec::new()),
    };
    let mut sql =
        format!("SELECT {SELECT_COLUMNS} FROM chronicle{clause} ORDER BY pass_id, step_seq");
    if let Some(limit) = limit {
        sql.push_str(" LIMIT ?");
        params.push(Value::Integer(limit as i64));
    }
    let rows = store.query(&sql, &params)?;
    rows.iter().map(row_to_record).collect()
}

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
        if !seen.insert(record_id(record)) {
            return Err(ChronicleError::DuplicateId {
                id: record_id(record),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// NIT-2 pin: the serde lowercase form, the hand-written [`parse`], and
    /// the `*_to_text` writers must never drift apart — a future enum
    /// variant has to update all three in lockstep or this fails.
    #[test]
    fn enum_text_forms_agree_across_serde_parse_and_to_text() {
        for (v, text) in [(Visibility::Gm, "gm"), (Visibility::Player, "player")] {
            assert_eq!(
                serde_json::to_string(&v).expect("serialize"),
                format!("\"{text}\""),
                "serde form must be the quoted lowercase text"
            );
            assert_eq!(v.as_text(), text);
            assert_eq!(Visibility::parse(text).expect("parse"), v);
        }
        for (p, text) in [
            (Provenance::Observed, "observed"),
            (Provenance::Simulated, "simulated"),
            (Provenance::Authored, "authored"),
        ] {
            assert_eq!(
                serde_json::to_string(&p).expect("serialize"),
                format!("\"{text}\""),
                "serde form must be the quoted lowercase text"
            );
            assert_eq!(provenance_to_text(p), text);
            assert_eq!(Provenance::parse(text).expect("parse"), p);
        }
        // Shared parse is error-free by design (T5 OQ-1): unknown TEXT is
        // `None`; chronicle's strictness maps it to `InvalidVisibility` on
        // its read paths (OQ-6).
        assert_eq!(Visibility::parse("public"), None);
        assert_eq!(Visibility::parse("unit-test"), None);
        assert!(matches!(
            Provenance::parse("unit-test"),
            Err(ChronicleError::InvalidProvenance { .. })
        ));
        // NIT-1 pin (T5 review): the stored TEXT forms must sort
        // lexicographically in the same order as the derived `Ord` — the
        // chronicle SQL audience filter (`visibility >= ?`) relies on this
        // invariant (see visibility.rs `as_text`).
        let variants = [Visibility::Gm, Visibility::Player];
        for a in variants {
            for b in variants {
                assert_eq!(
                    a < b,
                    a.as_text() < b.as_text(),
                    "TEXT order must mirror enum order"
                );
            }
        }
    }
}
