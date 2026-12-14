//! Memory DAL (§6.3, task 0009-T3): DDL for the four runtime-memory
//! tables, their CRUD surface, and the backfill idempotency helper.
//! Free functions over `&Store` (threads/dal.rs style) — this module
//! owns ALL memory SQL; the store layer only calls [`ensure_tables`]
//! for lifecycle convergence.
//!
//! Write path (D-7): INSERT/DELETE only, direct over the same conn as
//! the caller's staged txn (threads/dal.rs:527 precedent — no flow
//! `Effect::StoreWrite` consumer exists at T3); updates are
//! delete+insert (OQ-5), abort/checkpoint semantics ride the store.

use crate::store::Store;
use doltlite::{Row, Value};

use super::error::MemoryError;
use super::types::{Embedding, Salience, SoulRecord, SummaryRecord, UnitKind};

// --- DDL (additive only; existing tables untouched) --------------------------

/// The four §6.3 memory tables + access-path indexes. Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by [`ensure_tables`]
/// (OQ-2 ruling B additive-convergence pattern — no schema-version
/// bump, D-6). One statement per entry — the query channel prepares a
/// single statement per call.
pub(super) const MEMORY_TABLE_DDL: [&str; 6] = [
    "CREATE TABLE IF NOT EXISTS unit_embeddings (unit_kind TEXT NOT NULL, unit_id TEXT NOT NULL, content_hash TEXT NOT NULL, dim INTEGER NOT NULL, embedding TEXT NOT NULL, PRIMARY KEY (unit_kind, unit_id))",
    "CREATE INDEX IF NOT EXISTS unit_embeddings_hash ON unit_embeddings (content_hash)",
    "CREATE TABLE IF NOT EXISTS unit_salience (unit_kind TEXT NOT NULL, unit_id TEXT NOT NULL, score REAL NOT NULL, scored_day INTEGER NOT NULL, PRIMARY KEY (unit_kind, unit_id))",
    "CREATE TABLE IF NOT EXISTS summaries (summary_id TEXT PRIMARY KEY, tier INTEGER NOT NULL, scope TEXT, content TEXT NOT NULL, content_hash TEXT NOT NULL, source_ids TEXT NOT NULL, day INTEGER NOT NULL)",
    "CREATE INDEX IF NOT EXISTS summaries_tier_scope ON summaries (tier, scope)",
    "CREATE TABLE IF NOT EXISTS soul_records (char_id TEXT PRIMARY KEY, content_hash TEXT NOT NULL, payload TEXT NOT NULL, updated_day INTEGER NOT NULL)",
];

/// Column lists shared by every SELECT (row indices are positional —
/// must match the DDL column order).
const EMBED_COLUMNS: &str = "unit_kind, unit_id, content_hash, dim, embedding";
const SALIENCE_COLUMNS: &str = "unit_kind, unit_id, score, scored_day";
const SUMMARY_COLUMNS: &str = "summary_id, tier, scope, content, content_hash, source_ids, day";
const SOUL_COLUMNS: &str = "char_id, content_hash, payload, updated_day";

/// Ensure the four memory tables exist (store lifecycle convergence,
/// D-6): additive `CREATE TABLE IF NOT EXISTS`, idempotent re-run, no
/// schema-version bump (OQ-2 ruling B; the MIGRATIONS registry stays
/// empty — lore pattern verbatim).
pub fn ensure_tables(store: &Store) -> Result<(), MemoryError> {
    for statement in MEMORY_TABLE_DDL {
        store.query(statement, &[]).map_err(MemoryError::Store)?;
    }
    Ok(())
}

// --- row helpers (strict; corrupt rows refuse loudly) -------------------------

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, threads row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, MemoryError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            MemoryError::Store(crate::store::StoreError::Sql(format!(
                "memory row missing `{column}` cell"
            )))
        })
}

/// Optional text-or-null cell (nullable `scope`; present-but-not-text
/// is a corrupt row — threads `opt_text` precedent).
fn opt_text(row: &Row, idx: usize, column: &str) -> Result<Option<String>, MemoryError> {
    match row.get(idx) {
        Some(Value::Text(s)) => Ok(Some(s.clone())),
        Some(Value::Null) | None => Ok(None),
        _ => Err(MemoryError::Store(crate::store::StoreError::Sql(format!(
            "memory row column `{column}` is neither text nor null"
        )))),
    }
}

/// Non-null integer cell (missing/typed-wrong = corrupt row).
fn integer(row: &Row, idx: usize, column: &str) -> Result<i64, MemoryError> {
    row.get(idx).and_then(|v| v.as_i64()).ok_or_else(|| {
        MemoryError::Store(crate::store::StoreError::Sql(format!(
            "memory row column `{column}` is not an integer"
        )))
    })
}

/// Non-null real cell (`score`; missing/typed-wrong = corrupt row).
fn real(row: &Row, idx: usize, column: &str) -> Result<f64, MemoryError> {
    match row.get(idx) {
        Some(Value::Real(v)) => Ok(*v),
        _ => Err(MemoryError::Store(crate::store::StoreError::Sql(format!(
            "memory row column `{column}` is not a real"
        )))),
    }
}

/// Parse a stored `unit_kind` cell (closed discriminator — reserved
/// `chat` refused until D1 opens the vocabulary).
fn parse_kind(raw: &str) -> Result<UnitKind, MemoryError> {
    UnitKind::parse(raw).ok_or_else(|| MemoryError::BadUnitKind {
        raw: raw.to_string(),
    })
}

/// Read a stored `dim` cell as a positive integer (dim ≥ 1: an empty
/// vector is not an embedding; corrupt cell = named
/// [`MemoryError::BadDim`]).
fn dim_cell(row: &Row, idx: usize) -> Result<usize, MemoryError> {
    match row.get(idx) {
        Some(Value::Integer(v)) if *v >= 1 => Ok(*v as usize),
        Some(v) => Err(MemoryError::BadDim {
            raw: format!("{v:?}"),
        }),
        None => Err(MemoryError::BadDim {
            raw: "<missing>".to_string(),
        }),
    }
}

/// Parse a stored `embedding` cell: JSON array of finite numbers whose
/// length equals the row's `dim` (strict — corrupt cells refuse with
/// the named [`MemoryError::BadEmbedding`]; null/non-number entries
/// included).
fn parse_embedding(raw: &str, dim: usize) -> Result<Vec<f32>, MemoryError> {
    let bad = || MemoryError::BadEmbedding {
        raw: raw.to_string(),
    };
    let parsed: serde_json::Value = serde_json::from_str(raw).map_err(|_| bad())?;
    let Some(items) = parsed.as_array() else {
        return Err(bad());
    };
    let mut vector = Vec::with_capacity(items.len());
    for item in items {
        let Some(f) = item.as_f64() else {
            return Err(bad());
        };
        let f = f as f32;
        if !f.is_finite() {
            return Err(bad());
        }
        vector.push(f);
    }
    if vector.len() != dim {
        return Err(bad());
    }
    Ok(vector)
}

/// Parse a stored `source_ids` cell: JSON array of strings (provenance
/// integrity — drill-down to tier 0 depends on it, AC6).
fn parse_source_ids(raw: &str) -> Result<Vec<String>, MemoryError> {
    let bad = || MemoryError::BadSourceIds {
        raw: raw.to_string(),
    };
    let parsed: serde_json::Value = serde_json::from_str(raw).map_err(|_| bad())?;
    let Some(items) = parsed.as_array() else {
        return Err(bad());
    };
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        match item.as_str() {
            Some(s) => ids.push(s.to_string()),
            None => return Err(bad()),
        }
    }
    Ok(ids)
}

/// Parse a stored soul `payload` cell (T3 stores it opaquely — internal
/// shape owned by T6/§8; even invalid JSON refuses with the named
/// [`MemoryError::BadSoulPayload`]).
fn parse_payload(raw: &str) -> Result<serde_json::Value, MemoryError> {
    serde_json::from_str(raw).map_err(|_| MemoryError::BadSoulPayload {
        raw: raw.to_string(),
    })
}

/// Serialize a validated vector to the JSON-in-TEXT cell (D-1). Callers
/// MUST have rejected empty/non-finite vectors first — serde_json would
/// silently write `null` for NaN/inf, corrupting the cell.
fn embedding_cell(vector: &[f32]) -> Result<String, MemoryError> {
    serde_json::to_string(vector).map_err(|e| {
        MemoryError::Store(crate::store::StoreError::Sql(format!(
            "embedding serialization failed: {e}"
        )))
    })
}

// --- unit_embeddings CRUD (D-1/D-7: delete+insert only) ----------------------

/// Write (or replace) one embedding row. Dim guard (D-1): the first
/// write pins the store's dim; a later write with a different dim is
/// [`MemoryError::DimMismatch`]. Updates are delete+insert (D-7/OQ-5),
/// inside the caller's staged txn — abort discards, checkpoint commits.
pub fn put_embedding(
    store: &Store,
    kind: UnitKind,
    id: &str,
    content_hash: &str,
    vector: &[f32],
) -> Result<(), MemoryError> {
    if vector.is_empty() {
        return Err(MemoryError::BadEmbedding {
            raw: "<empty write vector>".to_string(),
        });
    }
    if !vector.iter().all(|f| f.is_finite()) {
        return Err(MemoryError::BadEmbedding {
            raw: "<non-finite entry in write vector>".to_string(),
        });
    }
    // Dim guard: pin at first write, refuse mismatch after.
    let rows = store
        .query("SELECT dim FROM unit_embeddings LIMIT 1", &[])
        .map_err(MemoryError::Store)?;
    if let Some(row) = rows.first() {
        let pinned = dim_cell(row, 0)?;
        if pinned != vector.len() {
            return Err(MemoryError::DimMismatch {
                expected: pinned,
                got: vector.len(),
            });
        }
    }
    let cell = embedding_cell(vector)?;
    let kind_val = Value::Text(kind.as_str().to_string());
    let id_val = Value::Text(id.to_string());
    store
        .query(
            "DELETE FROM unit_embeddings WHERE unit_kind = ? AND unit_id = ?",
            &[kind_val.clone(), id_val.clone()],
        )
        .map_err(MemoryError::Store)?;
    store
        .query(
            "INSERT INTO unit_embeddings (unit_kind, unit_id, content_hash, dim, embedding) \
             VALUES (?, ?, ?, ?, ?)",
            &[
                kind_val,
                id_val,
                Value::Text(content_hash.to_string()),
                Value::Integer(vector.len() as i64),
                Value::Text(cell),
            ],
        )
        .map_err(MemoryError::Store)?;
    Ok(())
}

/// One `unit_embeddings` row → [`Embedding`] (strict; every cell is
/// read through a named refusal).
fn row_to_embedding(row: &Row) -> Result<Embedding, MemoryError> {
    let dim = dim_cell(row, 3)?;
    Ok(Embedding {
        kind: parse_kind(&text(row, 0, "unit_kind")?)?,
        id: text(row, 1, "unit_id")?,
        content_hash: text(row, 2, "content_hash")?,
        dim,
        vector: parse_embedding(&text(row, 4, "embedding")?, dim)?,
    })
}

/// Fetch one embedding by (kind, id); `None` = no row.
pub fn get_embedding(
    store: &Store,
    kind: UnitKind,
    id: &str,
) -> Result<Option<Embedding>, MemoryError> {
    let rows = store
        .query(
            &format!(
                "SELECT {EMBED_COLUMNS} FROM unit_embeddings WHERE unit_kind = ? AND unit_id = ?"
            ),
            &[
                Value::Text(kind.as_str().to_string()),
                Value::Text(id.to_string()),
            ],
        )
        .map_err(MemoryError::Store)?;
    rows.first().map(row_to_embedding).transpose()
}

/// Backfill idempotency helper (§6.4:1236): true iff a row exists for
/// (kind, id) whose `content_hash` equals `content_hash` — the
/// scheduled backfill pass skips unchanged units and re-embeds changed
/// ones (delete+insert via [`put_embedding`]).
pub fn embedding_unchanged(
    store: &Store,
    kind: UnitKind,
    id: &str,
    content_hash: &str,
) -> Result<bool, MemoryError> {
    let rows = store
        .query(
            "SELECT content_hash FROM unit_embeddings WHERE unit_kind = ? AND unit_id = ?",
            &[
                Value::Text(kind.as_str().to_string()),
                Value::Text(id.to_string()),
            ],
        )
        .map_err(MemoryError::Store)?;
    match rows.first() {
        None => Ok(false),
        Some(row) => Ok(text(row, 0, "content_hash")? == content_hash),
    }
}

/// List all embeddings of one kind, ordered by unit_id (deterministic;
/// T5 hot-window recall consumes these for flat-scan cosine ranking,
/// D-5 — no vec index exists).
pub fn list_embeddings(store: &Store, kind: UnitKind) -> Result<Vec<Embedding>, MemoryError> {
    let rows = store
        .query(
            &format!(
                "SELECT {EMBED_COLUMNS} FROM unit_embeddings WHERE unit_kind = ? ORDER BY unit_id"
            ),
            &[Value::Text(kind.as_str().to_string())],
        )
        .map_err(MemoryError::Store)?;
    rows.iter().map(row_to_embedding).collect()
}

// --- unit_salience CRUD (D-2 side table) -------------------------------------

/// Set (replace) one salience row. `scored_day` is pass-injected — no
/// wall clock anywhere (D4); score constants are T5's (D5). Delete+
/// insert per D-7/OQ-5.
pub fn set_salience(
    store: &Store,
    kind: UnitKind,
    id: &str,
    score: f64,
    scored_day: i64,
) -> Result<(), MemoryError> {
    let kind_val = Value::Text(kind.as_str().to_string());
    let id_val = Value::Text(id.to_string());
    store
        .query(
            "DELETE FROM unit_salience WHERE unit_kind = ? AND unit_id = ?",
            &[kind_val.clone(), id_val.clone()],
        )
        .map_err(MemoryError::Store)?;
    store
        .query(
            "INSERT INTO unit_salience (unit_kind, unit_id, score, scored_day) \
             VALUES (?, ?, ?, ?)",
            &[
                kind_val,
                id_val,
                Value::Real(score),
                Value::Integer(scored_day),
            ],
        )
        .map_err(MemoryError::Store)?;
    Ok(())
}

/// One `unit_salience` row → [`Salience`] (strict).
fn row_to_salience(row: &Row) -> Result<Salience, MemoryError> {
    Ok(Salience {
        kind: parse_kind(&text(row, 0, "unit_kind")?)?,
        id: text(row, 1, "unit_id")?,
        score: real(row, 2, "score")?,
        scored_day: integer(row, 3, "scored_day")?,
    })
}

/// Fetch one salience row; `None` = no row.
pub fn get_salience(
    store: &Store,
    kind: UnitKind,
    id: &str,
) -> Result<Option<Salience>, MemoryError> {
    let rows = store
        .query(
            &format!(
                "SELECT {SALIENCE_COLUMNS} FROM unit_salience WHERE unit_kind = ? AND unit_id = ?"
            ),
            &[
                Value::Text(kind.as_str().to_string()),
                Value::Text(id.to_string()),
            ],
        )
        .map_err(MemoryError::Store)?;
    rows.first().map(row_to_salience).transpose()
}

/// Salience rows at or above `min_score` for one kind, ordered by
/// unit_id (deterministic) — T5 hot-window salient anchors (§6.4).
pub fn list_salience_at_least(
    store: &Store,
    kind: UnitKind,
    min_score: f64,
) -> Result<Vec<Salience>, MemoryError> {
    let rows = store
        .query(
            &format!(
                "SELECT {SALIENCE_COLUMNS} FROM unit_salience \
                 WHERE unit_kind = ? AND score >= ? ORDER BY unit_id"
            ),
            &[
                Value::Text(kind.as_str().to_string()),
                Value::Real(min_score),
            ],
        )
        .map_err(MemoryError::Store)?;
    rows.iter().map(row_to_salience).collect()
}

// --- summaries CRUD (D-3: tier records 1-3 + provenance) ---------------------

/// Create (or replace, delete+insert per D-7) one summary row. Tier is
/// validated in code — {1,2,3} only (tier 0 = chronicle, no rows; ≥4
/// unset, §6.5); [`MemoryError::BadTier`] on violation. `summary_id` is
/// caller-derived `{pass_id}#{step_seq}` (chronicle record-id pattern,
/// A3 — no new ID domain). `source_ids` serializes as the JSON-array
/// provenance cell (chronicle ids at tier 1, lower-tier summary ids at
/// tier 2/3 — drill-down to tier 0 always possible, AC6).
pub fn create_summary(store: &Store, record: &SummaryRecord) -> Result<(), MemoryError> {
    if !(1..=3).contains(&record.tier) {
        return Err(MemoryError::BadTier { tier: record.tier });
    }
    let source_ids = serde_json::to_string(&record.source_ids).map_err(|e| {
        MemoryError::Store(crate::store::StoreError::Sql(format!(
            "source_ids serialization failed: {e}"
        )))
    })?;
    let scope = record.scope.clone().map(Value::Text).unwrap_or(Value::Null);
    store
        .query(
            "DELETE FROM summaries WHERE summary_id = ?",
            &[Value::Text(record.summary_id.clone())],
        )
        .map_err(MemoryError::Store)?;
    store
        .query(
            "INSERT INTO summaries (summary_id, tier, scope, content, content_hash, \
             source_ids, day) VALUES (?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(record.summary_id.clone()),
                Value::Integer(record.tier),
                scope,
                Value::Text(record.content.clone()),
                Value::Text(record.content_hash.clone()),
                Value::Text(source_ids),
                Value::Integer(record.day),
            ],
        )
        .map_err(MemoryError::Store)?;
    Ok(())
}

/// One `summaries` row → [`SummaryRecord`] (strict; the stored tier is
/// re-validated — a corrupt out-of-range cell refuses with
/// [`MemoryError::BadTier`]).
fn row_to_summary(row: &Row) -> Result<SummaryRecord, MemoryError> {
    let tier = integer(row, 1, "tier")?;
    if !(1..=3).contains(&tier) {
        return Err(MemoryError::BadTier { tier });
    }
    Ok(SummaryRecord {
        summary_id: text(row, 0, "summary_id")?,
        tier,
        scope: opt_text(row, 2, "scope")?,
        content: text(row, 3, "content")?,
        content_hash: text(row, 4, "content_hash")?,
        source_ids: parse_source_ids(&text(row, 5, "source_ids")?)?,
        day: integer(row, 6, "day")?,
    })
}

/// Summaries for one tier, ordered by summary_id (deterministic).
/// `scope` `Some(s)` narrows to exact scope matches; `None` returns
/// every row of the tier (any scope, NULL included).
pub fn get_summaries(
    store: &Store,
    tier: i64,
    scope: Option<&str>,
) -> Result<Vec<SummaryRecord>, MemoryError> {
    if !(1..=3).contains(&tier) {
        return Err(MemoryError::BadTier { tier });
    }
    let (sql, params) = match scope {
        Some(s) => (
            format!(
                "SELECT {SUMMARY_COLUMNS} FROM summaries WHERE tier = ? AND scope = ? \
                 ORDER BY summary_id"
            ),
            vec![Value::Integer(tier), Value::Text(s.to_string())],
        ),
        None => (
            format!("SELECT {SUMMARY_COLUMNS} FROM summaries WHERE tier = ? ORDER BY summary_id"),
            vec![Value::Integer(tier)],
        ),
    };
    let rows = store.query(&sql, &params).map_err(MemoryError::Store)?;
    rows.iter().map(row_to_summary).collect()
}

/// List summaries across tiers, ordered by summary_id (deterministic) —
/// the T6 tier-transition scan surface. `tier` `Some(t)` narrows to one
/// tier (validated {1,2,3}, [`MemoryError::BadTier`]); `scope` `Some(s)`
/// narrows to exact scope matches. Both `None` = every summary row.
pub fn list_summaries(
    store: &Store,
    tier: Option<i64>,
    scope: Option<&str>,
) -> Result<Vec<SummaryRecord>, MemoryError> {
    // Validate the tier filter if present (same {1,2,3} rule as writes).
    if let Some(t) = tier.filter(|t| !(1..=3).contains(t)) {
        return Err(MemoryError::BadTier { tier: t });
    }
    // Build (clause, param) pairs in one pass so the WHERE text and the
    // positional params can never drift out of order.
    let mut sql = String::from("SELECT ");
    sql.push_str(SUMMARY_COLUMNS);
    sql.push_str(" FROM summaries");
    let mut filters: Vec<(&str, Value)> = Vec::new();
    if let Some(t) = tier {
        filters.push(("tier = ?", Value::Integer(t)));
    }
    if let Some(s) = scope {
        filters.push(("scope = ?", Value::Text(s.to_string())));
    }
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        let clauses: Vec<&str> = filters.iter().map(|(clause, _)| *clause).collect();
        sql.push_str(&clauses.join(" AND "));
    }
    sql.push_str(" ORDER BY summary_id");
    let params: Vec<Value> = filters.into_iter().map(|(_, v)| v).collect();
    let rows = store.query(&sql, &params).map_err(MemoryError::Store)?;
    rows.iter().map(row_to_summary).collect()
}

/// Drill-down provenance (AC6): the `source_ids` of one summary —
/// chronicle ids (tier 1) or lower-tier summary ids (tier 2/3), so
/// tier-0 drill-down is always reachable. Unknown id = named
/// [`MemoryError::UnknownSummary`].
pub fn summary_sources(store: &Store, summary_id: &str) -> Result<Vec<String>, MemoryError> {
    let rows = store
        .query(
            "SELECT source_ids FROM summaries WHERE summary_id = ?",
            &[Value::Text(summary_id.to_string())],
        )
        .map_err(MemoryError::Store)?;
    let Some(row) = rows.first() else {
        return Err(MemoryError::UnknownSummary {
            id: summary_id.to_string(),
        });
    };
    parse_source_ids(&text(row, 0, "source_ids")?)
}

// --- soul_records CRUD (D-4: compression-exemption marker) -------------------

/// Upsert one soul record (delete+insert per D-7/OQ-5): the payload
/// replaces wholesale — souls are updated via request→validate→apply
/// (§8, T6-owned flow), never patched cell-wise. `char_id` is NOT
/// gated against `characters` at T3 (T6 owns the write-time gate, D-4);
/// the table boundary IS the compression exemption (§6.5 — souls never
/// enter summaries, so no tier transition can decay them).
pub fn upsert_soul(store: &Store, record: &SoulRecord) -> Result<(), MemoryError> {
    let payload = serde_json::to_string(&record.payload).map_err(|e| {
        MemoryError::Store(crate::store::StoreError::Sql(format!(
            "soul payload serialization failed: {e}"
        )))
    })?;
    store
        .query(
            "DELETE FROM soul_records WHERE char_id = ?",
            &[Value::Text(record.char_id.clone())],
        )
        .map_err(MemoryError::Store)?;
    store
        .query(
            "INSERT INTO soul_records (char_id, content_hash, payload, updated_day) \
             VALUES (?, ?, ?, ?)",
            &[
                Value::Text(record.char_id.clone()),
                Value::Text(record.content_hash.clone()),
                Value::Text(payload),
                Value::Integer(record.updated_day),
            ],
        )
        .map_err(MemoryError::Store)?;
    Ok(())
}

/// One `soul_records` row → [`SoulRecord`] (strict; payload parsed —
/// invalid JSON refuses with [`MemoryError::BadSoulPayload`]).
fn row_to_soul(row: &Row) -> Result<SoulRecord, MemoryError> {
    Ok(SoulRecord {
        char_id: text(row, 0, "char_id")?,
        content_hash: text(row, 1, "content_hash")?,
        payload: parse_payload(&text(row, 2, "payload")?)?,
        updated_day: integer(row, 3, "updated_day")?,
    })
}

/// Fetch one soul record by char_id; `None` = no row (character has no
/// soul yet).
pub fn get_soul(store: &Store, char_id: &str) -> Result<Option<SoulRecord>, MemoryError> {
    let rows = store
        .query(
            &format!("SELECT {SOUL_COLUMNS} FROM soul_records WHERE char_id = ?"),
            &[Value::Text(char_id.to_string())],
        )
        .map_err(MemoryError::Store)?;
    rows.first().map(row_to_soul).transpose()
}
