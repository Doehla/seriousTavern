//! The items DAL (§4.4): DDL, catalog + owned-inventory CRUD, ref
//! validation gates, and the owner/scope query surface (T10 prep).
//! Free functions over `&ReadOnlyStore` (tombstone.rs style) — this module
//! owns ALL item SQL; the store layer only calls [`ensure_tables`] for
//! lifecycle convergence.
//!
//! # Two-layer model (D1)
//!
//! The §4.1/§4.3 two-layer pattern split across two tables:
//! `item_catalog` is the DEFINITION layer (what an item IS; may carry
//! `baseline` provenance — immutable content) and `item_owned` is the
//! CAMPAIGN layer (always campaign-native; no provenance column — the
//! catalog table IS the baseline layer). Owned rows reference catalog
//! entries by stable id.

use crate::shared::ids::EntityId;
use crate::store::ReadOnlyStore;
use doltlite::{Row, Value};

use super::error::ItemError;
use super::types::{CatalogItem, OwnedItem, Provenance};

/// Column lists shared by every SELECT (row indices are positional).
const CATALOG_SELECT_COLUMNS: &str =
    "catalog_id, name, description, category, resclass_ref, properties, provenance";
const OWNED_SELECT_COLUMNS: &str = "owned_id, catalog_ref, qty, owner_id, scope_ref";

// --- row helpers (strict; corrupt rows refuse loudly) -------------------------

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, orgs row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, ItemError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            ItemError::Store(crate::store::StoreError::Sql(format!(
                "item row missing `{column}` cell"
            )))
        })
}

/// Integer cell at `idx` (`qty`; same corruption contract).
fn int(row: &Row, idx: usize, column: &str) -> Result<i64, ItemError> {
    row.get(idx).and_then(|v| v.as_i64()).ok_or_else(|| {
        ItemError::Store(crate::store::StoreError::Sql(format!(
            "item row missing `{column}` cell"
        )))
    })
}

/// Optional text-or-null cell (nullable ref columns; present-but-not-text
/// is a corrupt row — orgs `opt_text` precedent).
fn opt_text(row: &Row, idx: usize, column: &str) -> Result<Option<String>, ItemError> {
    match row.get(idx) {
        Some(Value::Text(s)) => Ok(Some(s.clone())),
        Some(Value::Null) | None => Ok(None),
        _ => Err(ItemError::Store(crate::store::StoreError::Sql(format!(
            "item row column `{column}` is neither text nor null"
        )))),
    }
}

/// Parse a stored id cell; unparseable = corrupt data (named
/// [`ItemError::MalformedId`] carrying the raw string). 0015-T3:
/// `inventory_query` dispatch pre-parses owner_id/scope_ref with the
/// steered grammar reason before reaching the owned-mode fns — this
/// refusal is an unreachable backstop from dispatch, retained for
/// direct DAL callers.
fn parse_id(raw: &str) -> Result<EntityId, ItemError> {
    EntityId::parse(raw).map_err(|_| ItemError::MalformedId {
        raw: raw.to_string(),
    })
}

/// Parse a stored provenance cell (`baseline`/`campaign`; corrupt value
/// = named refusal — raw-seed precedent).
fn parse_provenance(raw: &str) -> Result<Provenance, ItemError> {
    Provenance::parse(raw).ok_or_else(|| ItemError::BadProvenance {
        raw: raw.to_string(),
    })
}

/// Parse a stored `properties` cell into the authored JSON blob
/// (corrupt/wrong-shape = [`ItemError::BadProperties`] — parse-strict,
/// the characters JSON-blob precedent: a corrupt row refuses loudly,
/// never silently defaults). The WRITE side takes a typed
/// [`serde_json::Value`] at the API boundary, so parse-strictness lives
/// HERE (row reads) only.
fn parse_properties(raw: &str) -> Result<serde_json::Value, ItemError> {
    serde_json::from_str(raw).map_err(|_| ItemError::BadProperties {
        raw: raw.to_string(),
    })
}

// --- row parsing (strict; corrupt rows refuse loudly) ----------------------------

/// Parse an `item_catalog` row (column order fixed by
/// [`CATALOG_SELECT_COLUMNS`]).
fn parse_catalog_row(row: Row) -> Result<CatalogItem, ItemError> {
    Ok(CatalogItem {
        catalog_id: parse_id(&text(&row, 0, "catalog_id")?)?,
        name: text(&row, 1, "name")?,
        description: text(&row, 2, "description")?,
        category: text(&row, 3, "category")?,
        resclass_ref: match opt_text(&row, 4, "resclass_ref")? {
            Some(raw) => Some(parse_id(&raw)?),
            None => None,
        },
        properties: parse_properties(&text(&row, 5, "properties")?)?,
        provenance: parse_provenance(&text(&row, 6, "provenance")?)?,
    })
}

/// Parse an `item_owned` row (column order fixed by
/// [`OWNED_SELECT_COLUMNS`]).
fn parse_owned_row(row: Row) -> Result<OwnedItem, ItemError> {
    Ok(OwnedItem {
        owned_id: parse_id(&text(&row, 0, "owned_id")?)?,
        catalog_ref: parse_id(&text(&row, 1, "catalog_ref")?)?,
        qty: int(&row, 2, "qty")?,
        owner_id: parse_id(&text(&row, 3, "owner_id")?)?,
        scope_ref: match opt_text(&row, 4, "scope_ref")? {
            Some(raw) => Some(parse_id(&raw)?),
            None => None,
        },
    })
}

/// Fetch one raw catalog row by id (`None` = absent).
fn fetch_raw_catalog(
    store: &ReadOnlyStore,
    id: &EntityId,
) -> Result<Option<CatalogItem>, ItemError> {
    let rows = store.query(
        &format!("SELECT {CATALOG_SELECT_COLUMNS} FROM item_catalog WHERE catalog_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_catalog_row).transpose()
}

// --- read surface ----------------------------------------------------------------

/// Fetch one catalog entry by id (§4.4). Absent id = `Ok(None)` (not
/// an error). NO audience filter — the catalog is global (§4.4 silent;
/// §8.3 `inventory_query` filters by owner/scope, not audience).
pub fn get_catalog_item(
    store: &ReadOnlyStore,
    id: &EntityId,
) -> Result<Option<CatalogItem>, ItemError> {
    fetch_raw_catalog(store, id)
}

/// List every catalog entry ordered by catalog_id (§4.4; 0015-T2
/// name-fragment search source — the catalog had no list path).
pub fn list_catalog_items(store: &ReadOnlyStore) -> Result<Vec<CatalogItem>, ItemError> {
    let rows = store.query(
        &format!("SELECT {CATALOG_SELECT_COLUMNS} FROM item_catalog ORDER BY catalog_id"),
        &[],
    )?;
    rows.into_iter().map(parse_catalog_row).collect()
}

/// List owned records whose `owner_id` matches `owner` EXACTLY (char OR
/// org — the caller passes the id string; D3/T10 prep). The id string
/// is parsed at the boundary (malformed = [`ItemError::MalformedId`]);
/// a well-formed id with no rows = empty list. Ordered by owned_id.
pub fn list_owned_by_owner(
    store: &ReadOnlyStore,
    owner: &str,
) -> Result<Vec<OwnedItem>, ItemError> {
    let owner_id = parse_id(owner)?;
    let rows = store.query(
        &format!(
            "SELECT {OWNED_SELECT_COLUMNS} FROM item_owned WHERE owner_id = ? ORDER BY owned_id"
        ),
        &[Value::Text(owner_id.as_str().to_string())],
    )?;
    rows.into_iter().map(parse_owned_row).collect()
}

/// List owned records whose `scope_ref` matches `scope` EXACTLY (D3/T10
/// prep — location queries). The id string is parsed at the boundary
/// (malformed = [`ItemError::MalformedId`]); NULL `scope_ref` rows NEVER
/// match (SQL equality semantics — an item "in no scope" is not "in
/// this scope"). Ordered by owned_id.
pub fn list_owned_by_scope(
    store: &ReadOnlyStore,
    scope: &str,
) -> Result<Vec<OwnedItem>, ItemError> {
    let scope_id = parse_id(scope)?;
    let rows = store.query(
        &format!(
            "SELECT {OWNED_SELECT_COLUMNS} FROM item_owned WHERE scope_ref = ? ORDER BY owned_id"
        ),
        &[Value::Text(scope_id.as_str().to_string())],
    )?;
    rows.into_iter().map(parse_owned_row).collect()
}
