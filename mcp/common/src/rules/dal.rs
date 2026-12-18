//! The rules DAL (§3.2): DDL, CRUD surface, apply-time ref gate, and the
//! two-pass load-time dangling report. Free functions over `&ReadOnlyStore`
//! (tombstone.rs style) — this module owns ALL rule SQL; the store layer
//! only calls [`ensure_tables`] for lifecycle convergence.

use crate::shared::ids::EntityId;
use crate::store::ReadOnlyStore;
use doltlite::{Row, Value};

use super::error::RulesError;
use super::types::{Provenance, RuleEntry, RuleKind, RuleModule};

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
pub fn get_module(
    store: &ReadOnlyStore,
    module_id: &EntityId,
) -> Result<Option<RuleModule>, RulesError> {
    let rows = store.query(
        "SELECT module_id, label, body, provenance, created_at \
         FROM rule_modules WHERE module_id = ?",
        &[Value::Text(module_id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_module_row).transpose()
}

/// Fetch one rule entry by id (§3.2); `None` when absent.
pub fn get_entry(
    store: &ReadOnlyStore,
    entry_id: &EntityId,
) -> Result<Option<RuleEntry>, RulesError> {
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
    store: &ReadOnlyStore,
    module_id: &EntityId,
) -> Result<Vec<RuleEntry>, RulesError> {
    let rows = store.query(
        "SELECT entry_id, module_id, kind, refs, body, provenance, created_at \
         FROM rule_entries WHERE module_id = ? ORDER BY entry_id",
        &[Value::Text(module_id.as_str().to_string())],
    )?;
    rows.into_iter().map(parse_entry_row).collect()
}
