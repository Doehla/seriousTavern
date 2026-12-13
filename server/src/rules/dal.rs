//! The rules DAL (§3.2): DDL, CRUD surface, apply-time ref gate, and the
//! two-pass load-time dangling report. Free functions over `&Store`
//! (tombstone.rs style) — this module owns ALL rule SQL; the store layer
//! only calls [`ensure_tables`] for lifecycle convergence.

use crate::ids::{self, EntityId, IdIndex};
use crate::store::Store;
use crate::tombstone;
use doltlite::{Row, Value};

use super::error::RulesError;
use super::types::{Provenance, RuleEntry, RuleKind, RuleModule};

// --- DDL (additive only; existing tables untouched) --------------------------

/// Rule table + access-path index statements (task 0006-T5). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by [`ensure_tables`]
/// (OQ-2 ruling B pattern, cf. the lore/scope convergence steps). One
/// statement per entry — the rules surface reaches the store through the
/// public query channel, which prepares a single statement per call.
pub(super) const RULE_TABLE_DDL: [&str; 4] = [
    "CREATE TABLE IF NOT EXISTS rule_modules (
        module_id TEXT PRIMARY KEY,
        label TEXT NOT NULL,
        body JSON TEXT NOT NULL DEFAULT '{}',
        provenance TEXT NOT NULL,
        created_at TEXT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS rule_entries (
        entry_id TEXT PRIMARY KEY,
        module_id TEXT NOT NULL REFERENCES rule_modules(module_id),
        kind TEXT NOT NULL CHECK(kind IN ('check','tracker','procedure')),
        refs JSON TEXT NOT NULL DEFAULT '[]',
        body JSON TEXT NOT NULL DEFAULT '{}',
        provenance TEXT NOT NULL,
        created_at TEXT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS rule_entries_module ON rule_entries (module_id)",
    "CREATE INDEX IF NOT EXISTS rule_entries_kind ON rule_entries (kind)",
];

// --- row helpers --------------------------------------------------------------

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, tombstone row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, RulesError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            RulesError::Store(crate::store::StoreError::Sql(format!(
                "rule row missing `{column}` cell"
            )))
        })
}

/// Parse a stored id cell; unparseable = corrupt data (named
/// [`RulesError::MalformedId`] carrying the raw string).
fn parse_id(raw: &str) -> Result<EntityId, RulesError> {
    EntityId::parse(raw).map_err(|_| RulesError::MalformedId {
        raw: raw.to_string(),
    })
}

/// Creation stamp: epoch milliseconds as TEXT (opaque bookkeeping — no
/// wall-clock dependence in tests, which never assert on this column).
fn now_stamp() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

// --- lifecycle ------------------------------------------------------------------

/// Idempotent convergence step: ensure the rule tables exist so stores
/// created before task 0006-T5 converge on open without a migration
/// framework. Additive DDL only — existing tables untouched.
pub fn ensure_tables(store: &Store) -> Result<(), RulesError> {
    for statement in RULE_TABLE_DDL {
        store.query(statement, &[])?;
    }
    Ok(())
}

// --- kind derivation + strict cell parsers (§3.2) --------------------------------

/// Derive an entry's kind from its id's kind segment (§3.2: the kind
/// segment IS the kind — data, never positional; a segment outside the
/// three registered kinds is a named mismatch error).
fn check_entry_id(id: &EntityId) -> Result<RuleKind, RulesError> {
    match RuleKind::parse(id.kind()) {
        Some(kind) if id.domain() == "rule" => Ok(kind),
        _ => Err(RulesError::BadKind {
            raw: id.as_str().to_string(),
        }),
    }
}

/// Parse a stored JSON cell (body/refs); unparseable = corrupt data
/// (named [`RulesError::InvalidBody`] carrying the raw string).
fn parse_json(raw: &str) -> Result<serde_json::Value, RulesError> {
    serde_json::from_str(raw).map_err(|_| RulesError::InvalidBody {
        raw: raw.to_string(),
    })
}

/// Parse a stored refs cell: a JSON array of id strings (§3.2 stable ids).
fn parse_refs(raw: &str) -> Result<Vec<EntityId>, RulesError> {
    let value = parse_json(raw)?;
    let mut ids = Vec::new();
    for item in value.as_array().ok_or_else(|| RulesError::InvalidBody {
        raw: raw.to_string(),
    })? {
        let text = item.as_str().ok_or_else(|| RulesError::InvalidBody {
            raw: raw.to_string(),
        })?;
        ids.push(parse_id(text)?);
    }
    Ok(ids)
}

/// Parse a stored provenance cell (named [`RulesError::BadProvenance`]).
fn parse_provenance(raw: &str) -> Result<Provenance, RulesError> {
    Provenance::parse(raw).ok_or_else(|| RulesError::BadProvenance {
        raw: raw.to_string(),
    })
}

// --- existence + live-id helpers ------------------------------------------------

/// Module existence (create-time duplicate guard).
fn module_exists(store: &Store, module_id: &EntityId) -> Result<bool, RulesError> {
    let rows = store.query(
        "SELECT module_id FROM rule_modules WHERE module_id = ?",
        &[Value::Text(module_id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Entry existence (create-time duplicate guard).
fn entry_exists(store: &Store, entry_id: &EntityId) -> Result<bool, RulesError> {
    let rows = store.query(
        "SELECT entry_id FROM rule_entries WHERE entry_id = ?",
        &[Value::Text(entry_id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Pass-1 id set for the apply-time gate (§1.2): every existing rule
/// module + entry id. Duplicate ids are impossible (PKs) — `index_ids`
/// would name one as a data bug.
fn live_rule_ids(store: &Store) -> Result<IdIndex, RulesError> {
    let mut ids: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT module_id FROM rule_modules ORDER BY module_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "module_id")?)?);
    }
    for row in store.query("SELECT entry_id FROM rule_entries ORDER BY entry_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "entry_id")?)?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

// --- create surface --------------------------------------------------------------

/// Create one rule module (§3.2). Validation order (deterministic):
/// duplicate guard, then insert. The body travels as JSON TEXT
/// (value-level round-trip, lore pattern); ids are assigned by the caller
/// — this module validates, never generates (§3.2).
pub fn create_module(
    store: &Store,
    module_id: &EntityId,
    label: &str,
    body: &serde_json::Value,
    provenance: Provenance,
) -> Result<(), RulesError> {
    if module_exists(store, module_id)? {
        return Err(RulesError::DuplicateModule {
            module_id: module_id.as_str().to_string(),
        });
    }
    store.query(
        "INSERT INTO rule_modules (module_id, label, body, provenance, created_at) \
         VALUES (?, ?, ?, ?, ?)",
        &[
            Value::Text(module_id.as_str().to_string()),
            Value::Text(label.to_string()),
            Value::Text(body.to_string()),
            Value::Text(provenance.as_str().to_string()),
            Value::Text(now_stamp()),
        ],
    )?;
    Ok(())
}

/// Create one rule entry (§3.2) behind the apply-time dangling gate
/// (§1.2). Validation order (deterministic): kind derivation from the id
/// segment (`rule.<check|tracker|procedure>.<slug>`) → duplicate guard →
/// module existence → ref gate.
/// The gate collects the module reference AND every ref, resolves them
/// against the live rule module+entry id set, and rejects with
/// [`crate::ids::IdError::UnresolvedRefs`] naming every missing id
/// (sorted, deduped) — surfaced as [`RulesError::Id`].
#[allow(clippy::too_many_arguments)]
pub fn create_entry(
    store: &Store,
    entry_id: &EntityId,
    module_id: &EntityId,
    body: &serde_json::Value,
    refs: &[EntityId],
    provenance: Provenance,
) -> Result<(), RulesError> {
    let kind = check_entry_id(entry_id)?;
    if entry_exists(store, entry_id)? {
        return Err(RulesError::DuplicateEntry {
            entry_id: entry_id.as_str().to_string(),
        });
    }
    if !module_exists(store, module_id)? {
        return Err(RulesError::UnknownModule {
            module_id: module_id.as_str().to_string(),
        });
    }
    let mut gate_refs: Vec<&EntityId> = vec![module_id];
    gate_refs.extend(refs.iter());
    ids::check_apply_refs(gate_refs.iter().copied(), &live_rule_ids(store)?)
        .map_err(RulesError::Id)?;
    let refs_json = serde_json::json!(refs.iter().map(EntityId::as_str).collect::<Vec<_>>());
    store.query(
        "INSERT INTO rule_entries \
         (entry_id, module_id, kind, refs, body, provenance, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(entry_id.as_str().to_string()),
            Value::Text(module_id.as_str().to_string()),
            Value::Text(kind.as_str().to_string()),
            Value::Text(refs_json.to_string()),
            Value::Text(body.to_string()),
            Value::Text(provenance.as_str().to_string()),
            Value::Text(now_stamp()),
        ],
    )?;
    Ok(())
}

// --- row parsing (strict; corrupt rows refuse loudly) ----------------------------

/// Parse a `rule_modules` row (column order fixed by the SELECTs below).
fn parse_module_row(row: Row) -> Result<RuleModule, RulesError> {
    Ok(RuleModule {
        module_id: parse_id(&text(&row, 0, "module_id")?)?,
        label: text(&row, 1, "label")?,
        body: parse_json(&text(&row, 2, "body")?)?,
        provenance: parse_provenance(&text(&row, 3, "provenance")?)?,
        created_at: text(&row, 4, "created_at")?,
    })
}

/// Parse a `rule_entries` row (column order fixed by the SELECTs below).
fn parse_entry_row(row: Row) -> Result<RuleEntry, RulesError> {
    let kind_raw = text(&row, 2, "kind")?;
    Ok(RuleEntry {
        entry_id: parse_id(&text(&row, 0, "entry_id")?)?,
        module_id: parse_id(&text(&row, 1, "module_id")?)?,
        kind: RuleKind::parse(&kind_raw).ok_or(RulesError::BadKind { raw: kind_raw })?,
        refs: parse_refs(&text(&row, 3, "refs")?)?,
        body: parse_json(&text(&row, 4, "body")?)?,
        provenance: parse_provenance(&text(&row, 5, "provenance")?)?,
        created_at: text(&row, 6, "created_at")?,
    })
}

// --- read surface ------------------------------------------------------------------

/// Fetch one rule module by id (§3.2); `None` when absent.
pub fn get_module(store: &Store, module_id: &EntityId) -> Result<Option<RuleModule>, RulesError> {
    let rows = store.query(
        "SELECT module_id, label, body, provenance, created_at \
         FROM rule_modules WHERE module_id = ?",
        &[Value::Text(module_id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_module_row).transpose()
}

/// Fetch one rule entry by id (§3.2); `None` when absent.
pub fn get_entry(store: &Store, entry_id: &EntityId) -> Result<Option<RuleEntry>, RulesError> {
    let rows = store.query(
        "SELECT entry_id, module_id, kind, refs, body, provenance, created_at \
         FROM rule_entries WHERE entry_id = ?",
        &[Value::Text(entry_id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_entry_row).transpose()
}

/// List one module's entries, ascending by entry id (§3.2: membership is
/// the referencing `module_id` field — never positional order).
pub fn list_entries_by_module(
    store: &Store,
    module_id: &EntityId,
) -> Result<Vec<RuleEntry>, RulesError> {
    let rows = store.query(
        "SELECT entry_id, module_id, kind, refs, body, provenance, created_at \
         FROM rule_entries WHERE module_id = ? ORDER BY entry_id",
        &[Value::Text(module_id.as_str().to_string())],
    )?;
    rows.into_iter().map(parse_entry_row).collect()
}

/// List every entry of one kind, ascending by entry id (§3.2 kind
/// separation — kind is derived data, queried not positional).
pub fn list_entries_by_kind(store: &Store, kind: RuleKind) -> Result<Vec<RuleEntry>, RulesError> {
    let rows = store.query(
        "SELECT entry_id, module_id, kind, refs, body, provenance, created_at \
         FROM rule_entries WHERE kind = ? ORDER BY entry_id",
        &[Value::Text(kind.as_str().to_string())],
    )?;
    rows.into_iter().map(parse_entry_row).collect()
}

/// Load-time two-pass dangling report (§1.2): pass 1 loads every live
/// rule module+entry id AND every entry's refs (plus each entry's
/// module_id reference — review MINOR-1); pass 2 resolves each ref
/// against live + tombstoned (`crate::tombstone`) and returns ONE report
/// (retired ≠ missing, sorted, deduped). Never fatal, never silent —
/// rule data stays readable alongside the report.
pub fn dangling_report(store: &Store) -> Result<crate::ids::DanglingReport, RulesError> {
    let live = live_rule_ids(store)?;
    let mut refs: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT module_id, refs FROM rule_entries", &[])? {
        // Review MINOR-1: collect the module_id reference too, so the
        // load-time report matches the apply-time gate's reference set
        // (a directly-deleted module row must show up here, not silently).
        refs.push(EntityId::parse(&text(&row, 0, "module_id")?)?);
        refs.extend(parse_refs(&text(&row, 1, "refs")?)?);
    }
    let tombstoned = tombstone::index(store).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => RulesError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => RulesError::Id(e),
    })?;
    Ok(ids::find_dangling(refs.iter(), &live, &tombstoned))
}
