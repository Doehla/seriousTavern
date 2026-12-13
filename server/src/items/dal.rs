//! The items DAL (§4.4): DDL, catalog + owned-inventory CRUD, ref
//! validation gates, and the owner/scope query surface (T10 prep).
//! Free functions over `&Store` (tombstone.rs style) — this module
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

use crate::ids::EntityId;
use crate::store::Store;
use crate::tombstone;
use doltlite::{Row, Value};

use super::error::ItemError;
use super::types::{CatalogItem, OwnedItem, Provenance};

// --- DDL (additive only; existing tables untouched) --------------------------

/// The item table statements (task 0007-T5). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by [`ensure_tables`]
/// (orgs DDL precedent). One statement per entry — the public query
/// channel prepares a single statement per call. Kind is encoded in the
/// id prefix (§4.4: catalog ids are `item.catalog.*`, owned ids are
/// `item.owned.*` — characters `check_entry_id` precedent), so neither
/// table carries a `kind` column.
///
/// # `item_owned.location` removal (D1 note)
///
/// The brief's draft DDL carried a `location TEXT NOT NULL DEFAULT ''`
/// column; it is REMOVED — location is expressed SOLELY by `scope_ref`
/// (§3.3 "locations are scope instances"; the `loc` id domain stays
/// registered-but-unused). Final owned DDL: five columns.
///
/// # Mutability rationale (D1 — recorded so the resolution is not
/// relitigated)
///
/// §4.4 says baseline entries "never change mid-campaign" AND that the
/// campaign may add catalog entries ("same pattern as §4.1/§4.3"),
/// while the ticket acceptance requires catalog CRUD. Resolution: the
/// update path EXISTS with an [`ItemError::ImmutableBaseline`] guard —
/// baseline-provenance rows refuse every update (they are materialized
/// content; edits go through the §9 pipeline proposal lifecycle,
/// Phase 5+), campaign-native rows are mutable. Provenance gates
/// mutability — the characters `fetch_mutable` precedent.
pub(super) const ITEM_TABLE_DDL: [&str; 2] = [
    "CREATE TABLE IF NOT EXISTS item_catalog (
        catalog_id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        description TEXT NOT NULL DEFAULT '',
        category TEXT NOT NULL DEFAULT '',
        resclass_ref TEXT,
        properties TEXT NOT NULL DEFAULT '{}',
        provenance TEXT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS item_owned (
        owned_id TEXT PRIMARY KEY,
        catalog_ref TEXT NOT NULL,
        qty INTEGER NOT NULL,
        owner_id TEXT NOT NULL,
        scope_ref TEXT
    )",
];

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
/// [`ItemError::MalformedId`] carrying the raw string).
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

// --- lifecycle ------------------------------------------------------------------

/// Idempotent convergence step: ensure the item tables exist so stores
/// created before task 0007-T5 converge on open without a migration
/// framework. Additive DDL only — existing tables untouched.
pub fn ensure_tables(store: &Store) -> Result<(), ItemError> {
    for statement in ITEM_TABLE_DDL {
        store.query(statement, &[])?;
    }
    Ok(())
}

// --- existence + live-id helpers ------------------------------------------------

/// Catalog existence (create-time duplicate guard; retire unknown-row
/// guard; the orgs/event seams' live-set source).
fn catalog_exists(store: &Store, id: &EntityId) -> Result<bool, ItemError> {
    let rows = store.query(
        "SELECT catalog_id FROM item_catalog WHERE catalog_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Owned existence (create-time duplicate guard; update/retire unknown-row
/// guard; the event seam's live-set source).
fn owned_exists(store: &Store, id: &EntityId) -> Result<bool, ItemError> {
    let rows = store.query(
        "SELECT owned_id FROM item_owned WHERE owned_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether a `char.*` ref resolves to a LIVE character row (owner
/// gate; per-module private helper — the orgs `char_live` pattern, no
/// shared helper, T3 review verdict).
fn char_live(store: &Store, id: &EntityId) -> Result<bool, ItemError> {
    let rows = store.query(
        "SELECT id FROM characters WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether an `org.*` ref resolves to a LIVE org row (owner gate;
/// per-module private helper — the orgs module's private org lookup).
fn org_live(store: &Store, id: &EntityId) -> Result<bool, ItemError> {
    let rows = store.query(
        "SELECT org_id FROM orgs WHERE org_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

// --- write-time validation gates (§4.4/D2a normative contracts) ---------------

/// Gate a catalog `resclass_ref` (§4.4/D1 GRAMMAR-ONLY seam): `resclass.*`
/// domain check ONLY. `resclass` is a registry-only domain with no record
/// table at T5 (like `pred`), so the existence gate lands with the
/// resclass tables — until then a well-formed `resclass.*` id is
/// accepted without a row behind it. Excluded from any dangling report
/// for the same reason.
fn gate_resclass_ref(resclass_ref: &EntityId) -> Result<(), ItemError> {
    if resclass_ref.domain() != "resclass" {
        return Err(ItemError::BadResclassRef {
            raw: resclass_ref.as_str().to_string(),
        });
    }
    Ok(())
}

/// Gate an owned `scope_ref` location anchor (§3.3; orgs
/// `gate_scope_ref` precedent): `scope.*` grammar, then a LIVE scope
/// instance. [`ItemError::BadScopeRef`] / [`ItemError::UnknownScopeRef`].
fn gate_scope_ref(store: &Store, id: &EntityId, scope_ref: &EntityId) -> Result<(), ItemError> {
    if scope_ref.domain() != "scope" {
        return Err(ItemError::BadScopeRef {
            raw: scope_ref.as_str().to_string(),
        });
    }
    if store.get_scope_instance(scope_ref.as_str())?.is_none() {
        return Err(ItemError::UnknownScopeRef {
            id: id.as_str().to_string(),
            scope_ref: scope_ref.as_str().to_string(),
        });
    }
    Ok(())
}

// --- create surface --------------------------------------------------------------

/// Create one item catalog entry (§4.4 baseline layer; ids assigned by
/// the caller — this module validates, never generates). Validation
/// order (deterministic; D2a create chain): name non-empty (named
/// [`ItemError::EmptyName`] FIRST — T2 NIT-1 lesson) → id domain
/// (`item.*`) → id-kind agreement (`item.catalog.*`; characters
/// `check_entry_id` precedent) → duplicate guard → `resclass_ref`
/// grammar (seam) → INSERT. Provenance/properties validity is
/// TYPE-enforced at this boundary (`Provenance` enum /
/// `serde_json::Value`) — the brief's "provenance valid → properties
/// JSON parse" steps are parse-strict row-READ concerns only
/// ([`parse_provenance`] / [`parse_properties`]). Baseline rows are
/// immutable content from here on (guard on every update path).
#[allow(clippy::too_many_arguments)]
pub fn create_catalog_item(
    store: &Store,
    id: &EntityId,
    provenance: Provenance,
    name: &str,
    description: &str,
    category: &str,
    resclass_ref: Option<&EntityId>,
    properties: &serde_json::Value,
) -> Result<(), ItemError> {
    if name.is_empty() {
        return Err(ItemError::EmptyName {
            id: id.as_str().to_string(),
        });
    }
    if id.domain() != "item" {
        return Err(ItemError::BadDomain {
            raw: id.as_str().to_string(),
        });
    }
    if id.kind() != "catalog" {
        return Err(ItemError::BadKind {
            raw: id.as_str().to_string(),
        });
    }
    if catalog_exists(store, id)? {
        return Err(ItemError::DuplicateCatalog {
            id: id.as_str().to_string(),
        });
    }
    if let Some(resclass) = resclass_ref {
        gate_resclass_ref(resclass)?;
    }
    store.query(
        "INSERT INTO item_catalog \
         (catalog_id, name, description, category, resclass_ref, properties, \
          provenance) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(id.as_str().to_string()),
            Value::Text(name.to_string()),
            Value::Text(description.to_string()),
            Value::Text(category.to_string()),
            resclass_ref
                .map(|r| Value::Text(r.as_str().to_string()))
                .unwrap_or(Value::Null),
            Value::Text(properties.to_string()),
            Value::Text(provenance.as_str().to_string()),
        ],
    )?;
    Ok(())
}

/// Create one owned item record (§4.4 campaign layer; ids assigned by
/// the caller). Validation order (deterministic; D2a create chain): id
/// domain (`item.*`) → id-kind agreement (`item.owned.*`) → duplicate
/// guard → `catalog_ref` gate (`item.catalog.*` prefix + LIVE
/// `item_catalog` row; wrong prefix AND unknown row are ONE named
/// error, [`ItemError::UnknownCatalogRef`] — orgs `UnknownArchetype`
/// precedent) → `owner_id` gate (LIVE `char.*`/`org.*` row; ONE named
/// error for wrong domain + unknown row, [`ItemError::UnknownOwner`] —
/// orgs `UnknownCharMember` precedent) → `scope_ref` gate (live scope
/// instance) → `qty` ≥ 0 (0 = valid empty stack) → INSERT.
pub fn create_owned_item(
    store: &Store,
    id: &EntityId,
    catalog_ref: &EntityId,
    qty: i64,
    owner_id: &EntityId,
    scope_ref: Option<&EntityId>,
) -> Result<(), ItemError> {
    if id.domain() != "item" {
        return Err(ItemError::BadDomain {
            raw: id.as_str().to_string(),
        });
    }
    if id.kind() != "owned" {
        return Err(ItemError::BadKind {
            raw: id.as_str().to_string(),
        });
    }
    if owned_exists(store, id)? {
        return Err(ItemError::DuplicateOwned {
            id: id.as_str().to_string(),
        });
    }
    if catalog_ref.domain() != "item" || catalog_ref.kind() != "catalog" {
        return Err(ItemError::UnknownCatalogRef {
            id: id.as_str().to_string(),
            catalog_ref: catalog_ref.as_str().to_string(),
        });
    }
    if !catalog_exists(store, catalog_ref)? {
        return Err(ItemError::UnknownCatalogRef {
            id: id.as_str().to_string(),
            catalog_ref: catalog_ref.as_str().to_string(),
        });
    }
    let owner_live = match owner_id.domain() {
        "char" => char_live(store, owner_id)?,
        "org" => org_live(store, owner_id)?,
        _ => false,
    };
    if !owner_live {
        return Err(ItemError::UnknownOwner {
            id: id.as_str().to_string(),
            owner: owner_id.as_str().to_string(),
        });
    }
    if let Some(scope) = scope_ref {
        gate_scope_ref(store, id, scope)?;
    }
    if qty < 0 {
        return Err(ItemError::BadQty {
            raw: qty.to_string(),
        });
    }
    store.query(
        "INSERT INTO item_owned (owned_id, catalog_ref, qty, owner_id, scope_ref) \
         VALUES (?, ?, ?, ?, ?)",
        &[
            Value::Text(id.as_str().to_string()),
            Value::Text(catalog_ref.as_str().to_string()),
            Value::Integer(qty),
            Value::Text(owner_id.as_str().to_string()),
            scope_ref
                .map(|r| Value::Text(r.as_str().to_string()))
                .unwrap_or(Value::Null),
        ],
    )?;
    Ok(())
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
fn fetch_raw_catalog(store: &Store, id: &EntityId) -> Result<Option<CatalogItem>, ItemError> {
    let rows = store.query(
        &format!("SELECT {CATALOG_SELECT_COLUMNS} FROM item_catalog WHERE catalog_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_catalog_row).transpose()
}

/// Fetch one raw owned row by id (`None` = absent).
fn fetch_raw_owned(store: &Store, id: &EntityId) -> Result<Option<OwnedItem>, ItemError> {
    let rows = store.query(
        &format!("SELECT {OWNED_SELECT_COLUMNS} FROM item_owned WHERE owned_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_owned_row).transpose()
}

// --- read surface ----------------------------------------------------------------

/// Fetch one catalog entry by id (§4.4). Absent id = `Ok(None)` (not
/// an error). NO audience filter — the catalog is global (§4.4 silent;
/// §8.3 `inventory_query` filters by owner/scope, not audience).
pub fn get_catalog_item(store: &Store, id: &EntityId) -> Result<Option<CatalogItem>, ItemError> {
    fetch_raw_catalog(store, id)
}

/// List catalog entries ordered by id (deterministic; byte-determinism
/// requirement). NO filters at T5 (minimal surface; T10 `inventory_query`
/// extends — D3).
pub fn list_catalog_items(store: &Store) -> Result<Vec<CatalogItem>, ItemError> {
    let rows = store.query(
        &format!("SELECT {CATALOG_SELECT_COLUMNS} FROM item_catalog ORDER BY catalog_id"),
        &[],
    )?;
    rows.into_iter().map(parse_catalog_row).collect()
}

/// Fetch one owned record by id. Absent id = `Ok(None)` (not an error).
pub fn get_owned(store: &Store, id: &EntityId) -> Result<Option<OwnedItem>, ItemError> {
    fetch_raw_owned(store, id)
}

/// List owned records ordered by id (deterministic). NO filters at T5
/// (minimal surface; T10 extends — D3).
pub fn list_owned_items(store: &Store) -> Result<Vec<OwnedItem>, ItemError> {
    let rows = store.query(
        &format!("SELECT {OWNED_SELECT_COLUMNS} FROM item_owned ORDER BY owned_id"),
        &[],
    )?;
    rows.into_iter().map(parse_owned_row).collect()
}

/// List owned records whose `owner_id` matches `owner` EXACTLY (char OR
/// org — the caller passes the id string; D3/T10 prep). The id string
/// is parsed at the boundary (malformed = [`ItemError::MalformedId`]);
/// a well-formed id with no rows = empty list. Ordered by owned_id.
pub fn list_owned_by_owner(store: &Store, owner: &str) -> Result<Vec<OwnedItem>, ItemError> {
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
pub fn list_owned_by_scope(store: &Store, scope: &str) -> Result<Vec<OwnedItem>, ItemError> {
    let scope_id = parse_id(scope)?;
    let rows = store.query(
        &format!(
            "SELECT {OWNED_SELECT_COLUMNS} FROM item_owned WHERE scope_ref = ? ORDER BY owned_id"
        ),
        &[Value::Text(scope_id.as_str().to_string())],
    )?;
    rows.into_iter().map(parse_owned_row).collect()
}

// --- update surface ----------------------------------------------------------------

/// Fetch the catalog row and apply the D1 immutability guard:
/// baseline-provenance rows refuse every update path with
/// [`ItemError::ImmutableBaseline`] (orgs `fetch_mutable` precedent);
/// absent rows refuse with [`ItemError::UnknownCatalogItem`].
fn fetch_mutable_catalog(store: &Store, id: &EntityId) -> Result<CatalogItem, ItemError> {
    let record = fetch_raw_catalog(store, id)?.ok_or_else(|| ItemError::UnknownCatalogItem {
        id: id.as_str().to_string(),
    })?;
    if record.provenance == Provenance::Baseline {
        return Err(ItemError::ImmutableBaseline {
            id: id.as_str().to_string(),
        });
    }
    Ok(record)
}

/// Update mutable catalog fields (§4.4; D1 immutability guard) —
/// campaign-native rows only. Patch semantics: each parameter `None`
/// leaves that column UNCHANGED; `Some` replaces it wholesale. Changed
/// fields re-gate BEFORE the UPDATE (T2/T4 precedent): `name`
/// non-empty, `resclass_ref` grammar. All-`None` = named
/// [`ItemError::NoChange`] (edges `update_edge` precedent — a named
/// refusal, not a silent no-op). `catalog_id`/`provenance` are
/// IMMUTABLE after create (no parameter for them here). `resclass_ref`
/// cannot be CLEARED at T5 (COALESCE patch: `None` = unchanged, never
/// "set to NULL" — same contract as orgs `scope_ref`).
#[allow(clippy::too_many_arguments)]
pub fn update_catalog_item(
    store: &Store,
    id: &EntityId,
    name: Option<&str>,
    description: Option<&str>,
    category: Option<&str>,
    resclass_ref: Option<&EntityId>,
    properties: Option<&serde_json::Value>,
) -> Result<(), ItemError> {
    if name.is_none()
        && description.is_none()
        && category.is_none()
        && resclass_ref.is_none()
        && properties.is_none()
    {
        return Err(ItemError::NoChange {
            id: id.as_str().to_string(),
        });
    }
    fetch_mutable_catalog(store, id)?;
    if name.is_some_and(str::is_empty) {
        return Err(ItemError::EmptyName {
            id: id.as_str().to_string(),
        });
    }
    if let Some(resclass) = resclass_ref {
        gate_resclass_ref(resclass)?;
    }
    // One COALESCE UPDATE (single-statement query channel): a NULL
    // parameter keeps the stored column — `None` means "unchanged" at
    // this layer, never "set to NULL".
    let name_val = name.map(|n| Value::Text(n.to_string()));
    let description_val = description.map(|d| Value::Text(d.to_string()));
    let category_val = category.map(|c| Value::Text(c.to_string()));
    let resclass_val = resclass_ref.map(|r| Value::Text(r.as_str().to_string()));
    let properties_val = properties.map(|p| Value::Text(p.to_string()));
    store.query(
        "UPDATE item_catalog SET name = COALESCE(?, name), \
         description = COALESCE(?, description), \
         category = COALESCE(?, category), \
         resclass_ref = COALESCE(?, resclass_ref), \
         properties = COALESCE(?, properties) \
         WHERE catalog_id = ?",
        &[
            name_val.unwrap_or(Value::Null),
            description_val.unwrap_or(Value::Null),
            category_val.unwrap_or(Value::Null),
            resclass_val.unwrap_or(Value::Null),
            properties_val.unwrap_or(Value::Null),
            Value::Text(id.as_str().to_string()),
        ],
    )?;
    Ok(())
}

/// Update mutable owned fields (§4.4 exact: "Quantity and location are
/// campaign-mutable fields") — [`qty`](OwnedItem::qty) and
/// [`scope_ref`](OwnedItem::scope_ref) ONLY. `catalog_ref` and
/// `owner_id` are IMMUTABLE after create: transfer/acquisition are
/// chronicle events (§4.4 "Mutations are events"; W-class
/// `item_transfer`, Phase 5+), never direct row edits — the API shape
/// (no parameter for them) proves it. Patch semantics as
/// [`update_catalog_item`]; all-`None` = [`ItemError::NoChange`].
/// Owned rows carry NO provenance column (the catalog table IS the
/// baseline layer), so there is no immutability guard here — unknown
/// rows refuse with [`ItemError::UnknownOwnedItem`]. Changed fields
/// re-gate BEFORE the UPDATE: `scope_ref` live-instance gate, `qty`
/// ≥ 0.
pub fn update_owned_item(
    store: &Store,
    id: &EntityId,
    qty: Option<i64>,
    scope_ref: Option<&EntityId>,
) -> Result<(), ItemError> {
    if qty.is_none() && scope_ref.is_none() {
        return Err(ItemError::NoChange {
            id: id.as_str().to_string(),
        });
    }
    if !owned_exists(store, id)? {
        return Err(ItemError::UnknownOwnedItem {
            id: id.as_str().to_string(),
        });
    }
    if let Some(scope) = scope_ref {
        gate_scope_ref(store, id, scope)?;
    }
    if qty.is_some_and(|q| q < 0) {
        return Err(ItemError::BadQty {
            raw: qty.expect("checked Some above").to_string(),
        });
    }
    // One COALESCE UPDATE (single-statement query channel): a NULL
    // parameter keeps the stored column — `None` means "unchanged" at
    // this layer, never "set to NULL" (`scope_ref` cannot be CLEARED
    // at T5 — same contract as orgs `scope_ref`).
    let qty_val = qty.map(Value::Integer);
    let scope_val = scope_ref.map(|r| Value::Text(r.as_str().to_string()));
    store.query(
        "UPDATE item_owned SET qty = COALESCE(?, qty), \
         scope_ref = COALESCE(?, scope_ref) \
         WHERE owned_id = ?",
        &[
            qty_val.unwrap_or(Value::Null),
            scope_val.unwrap_or(Value::Null),
            Value::Text(id.as_str().to_string()),
        ],
    )?;
    Ok(())
}

// --- retirement (§1.8/§4.4) ---------------------------------------------------------

/// Retire a catalog entry: DELETE the row + [`tombstone::add`] so later
/// refs (owned `catalog_ref`, event `resource_reqs`, org stock) classify
/// Retired, never Missing (§1.8/§1.2 pattern — the `retire_org`
/// precedent; baseline entries ARE retirable). Unknown id refuses with
/// [`ItemError::UnknownCatalogItem`] and mints NO tombstone — otherwise
/// a ref to a never-existent id would misclassify Retired instead of
/// Missing. NO ref-gating on retire — dangling reports catch later refs
/// (edges/characters/orgs precedent).
pub fn retire_catalog_item(store: &Store, id: &EntityId, reason: &str) -> Result<(), ItemError> {
    if !catalog_exists(store, id)? {
        return Err(ItemError::UnknownCatalogItem {
            id: id.as_str().to_string(),
        });
    }
    store.query(
        "DELETE FROM item_catalog WHERE catalog_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    tombstone::add(store, id, reason).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => ItemError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => ItemError::Id(e),
    })?;
    Ok(())
}

/// Retire an owned record: DELETE the row + [`tombstone::add`] (same
/// contract as [`retire_catalog_item`]; unknown id refuses with
/// [`ItemError::UnknownOwnedItem`] and mints NO tombstone).
pub fn retire_owned_item(store: &Store, id: &EntityId, reason: &str) -> Result<(), ItemError> {
    if !owned_exists(store, id)? {
        return Err(ItemError::UnknownOwnedItem {
            id: id.as_str().to_string(),
        });
    }
    store.query(
        "DELETE FROM item_owned WHERE owned_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    tombstone::add(store, id, reason).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => ItemError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => ItemError::Id(e),
    })?;
    Ok(())
}
