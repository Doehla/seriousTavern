//! The edges DAL (§4.2): DDL, typed-relationship-edge CRUD with dated
//! evolution history, visibility-filtered reads, the recursive-CTE
//! reachability traversal (§6.3 SqliteGraph pattern — first use in code),
//! retirement via tombstone (§1.8), and the two-pass load-time dangling
//! report (§1.2). Free functions over `&Store` (characters/dal.rs style) —
//! this module owns ALL edge SQL; the store layer only calls
//! [`ensure_tables`] for lifecycle convergence.
//!
//! Derived views are NEVER stored (§4.2/§6.3): traversal paths are
//! recursive-CTE queries over the plain-SQL `edges` table, computed per
//! call.
//!
//! The `believed_by` JSON is the §4-side WITNESS POINTER only: belief
//! RECORDS are AUTHORITATIVE for believed-by resolution (§5.3
//! L911-913 — the beliefs DAL resolves believed-by views over belief
//! records, never this JSON; no sync mechanism by design, T3-b — sync
//! belongs to the §9 W-tool path).

use crate::ids::{self, EntityId, IdIndex};
use crate::store::Store;
use crate::tombstone;
use crate::visibility::Visibility;
use doltlite::{Row, Value};

use super::error::EdgeError;
use super::types::{EdgeFilter, EdgeRecord, EvolutionEntry, TraversalRow};

// --- DDL (additive only; existing tables untouched) --------------------------

/// Edge tables + access-path index statements (task 0007-T3). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by [`ensure_tables`]
/// (rules/dal.rs precedent). One statement per entry — the public query
/// channel prepares a single statement per call.
pub(super) const EDGE_TABLE_DDL: [&str; 5] = [
    "CREATE TABLE IF NOT EXISTS edges (
        id          TEXT PRIMARY KEY,
        label       TEXT NOT NULL,
        from_id     TEXT NOT NULL,
        to_id       TEXT NOT NULL,
        directed    INTEGER NOT NULL,
        kind        TEXT NOT NULL,
        strength    INTEGER,
        visibility  TEXT NOT NULL,
        scope_ref   TEXT,
        belief_ref  TEXT,
        believed_by TEXT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS edge_evolution (
        edge_id  TEXT NOT NULL,
        seq      INTEGER NOT NULL,
        day      INTEGER NOT NULL,
        kind     TEXT,
        strength INTEGER,
        note     TEXT,
        PRIMARY KEY (edge_id, seq)
    )",
    "CREATE INDEX IF NOT EXISTS idx_edges_from ON edges(from_id)",
    "CREATE INDEX IF NOT EXISTS idx_edges_to ON edges(to_id)",
    "CREATE INDEX IF NOT EXISTS idx_edges_scope ON edges(scope_ref)",
];

/// Column list shared by every edge SELECT (row indices are positional).
const SELECT_COLUMNS: &str = "id, label, from_id, to_id, directed, kind, strength, \
     visibility, scope_ref, belief_ref, believed_by";

// --- row helpers (strict; corrupt rows refuse loudly) -------------------------

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, characters row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, EdgeError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            EdgeError::Store(crate::store::StoreError::Sql(format!(
                "edge row missing `{column}` cell"
            )))
        })
}

/// Optional text-or-null cell (nullable ref columns; characters `opt_text`
/// precedent — present-but-not-text is a corrupt row).
fn opt_text(row: &Row, idx: usize, column: &str) -> Result<Option<String>, EdgeError> {
    match row.get(idx) {
        Some(Value::Text(s)) => Ok(Some(s.clone())),
        Some(Value::Null) | None => Ok(None),
        _ => Err(EdgeError::Store(crate::store::StoreError::Sql(format!(
            "edge row column `{column}` is neither text nor null"
        )))),
    }
}

/// Integer cell at `idx` (`directed` 0/1); same corruption contract.
fn int(row: &Row, idx: usize, column: &str) -> Result<i64, EdgeError> {
    row.get(idx).and_then(|v| v.as_i64()).ok_or_else(|| {
        EdgeError::Store(crate::store::StoreError::Sql(format!(
            "edge row missing `{column}` cell"
        )))
    })
}

/// Integer-or-NULL cell at `idx` (`strength`; event `opt_int` precedent —
/// `Some(Value::Null)` and `None` are both NULL).
fn opt_int(row: &Row, idx: usize, column: &str) -> Result<Option<i64>, EdgeError> {
    match row.get(idx) {
        Some(Value::Integer(n)) => Ok(Some(*n)),
        Some(Value::Null) | None => Ok(None),
        _ => Err(EdgeError::Store(crate::store::StoreError::Sql(format!(
            "edge row column `{column}` must be an integer or NULL"
        )))),
    }
}

/// Parse a stored id cell; unparseable = corrupt data (named
/// [`EdgeError::MalformedId`] carrying the raw string).
fn parse_id(raw: &str) -> Result<EntityId, EdgeError> {
    EntityId::parse(raw).map_err(|_| EdgeError::MalformedId {
        raw: raw.to_string(),
    })
}

/// Parse a stored `believed_by` cell: a JSON array of id strings (§4.2
/// witness list); corrupt rows refuse with [`EdgeError::InvalidBelievedBy`].
/// Domain re-checking is NOT done here — the write gate ([`create_edge`])
/// enforces `char.*`/`org.*`; a stored row that violates it is corrupt
/// data, surfaced via the same named error.
///
/// NON-AUTHORITATIVE (§5.3 L911-913; 0008-T3 D4): this JSON is the §4-
/// side pointer only — belief RECORDS are authoritative for believed-by
/// resolution (the beliefs DAL's views resolve over belief records,
/// never this JSON); no sync mechanism by design (T3-b — sync belongs
/// to the §9 W-tool path).
fn parse_believed_by(raw: &str) -> Result<Vec<EntityId>, EdgeError> {
    let bad = || EdgeError::InvalidBelievedBy {
        raw: raw.to_string(),
    };
    let value = serde_json::from_str::<serde_json::Value>(raw).map_err(|_| bad())?;
    let arr = value.as_array().ok_or_else(bad)?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(bad)?;
        out.push(EntityId::parse(s).map_err(|_| bad())?);
    }
    Ok(out)
}
// --- lifecycle + shared helpers ----------------------------------------------

/// Create/upgrade the edge tables (idempotent DDL; store/db.rs calls this
/// on every create/open — rules/characters lifecycle precedent).
pub fn ensure_tables(store: &Store) -> Result<(), EdgeError> {
    for stmt in EDGE_TABLE_DDL {
        store.query(stmt, &[])?;
    }
    Ok(())
}

/// Whether an edge row exists (duplicate guard input; characters
/// `character_exists` precedent).
fn edge_exists(store: &Store, id: &EntityId) -> Result<bool, EdgeError> {
    let rows = store.query(
        "SELECT id FROM edges WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether a `char.*` endpoint resolves to a LIVE character row (§4.2
/// endpoint gate; T2 `archetype_ref` precedent).
fn character_live(store: &Store, id: &EntityId) -> Result<bool, EdgeError> {
    let rows = store.query(
        "SELECT id FROM characters WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether an `org.*` endpoint resolves to a LIVE org row (§4.2
/// endpoint gate at T4; per-module private helper — the characters/
/// edges `character_live` pattern, no shared helper).
fn org_live(store: &Store, id: &EntityId) -> Result<bool, EdgeError> {
    let rows = store.query(
        "SELECT org_id FROM orgs WHERE org_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Pass-1 id set for the two-pass report (§1.2; characters
/// `live_ref_ids` precedent — duplicated per-module rather than shared,
/// the event `live_event_ids` pattern): character ids ∪ org ids ∪
/// scope-instance ids ∪ rule module/entry ids ∪ belief ids. The live set
/// spans every domain edge refs point at, so char/org endpoints
/// (`char.*`/`org.*`), `scope_ref` (`scope.*`), and `belief_ref`
/// (`belief.*`, 0008-T3 D4) each resolve against their own domain's live
/// rows (orgs join the union at T4). Duplicate
/// ids are impossible (PKs) — `index_ids` would name one as a data bug.
fn live_ref_ids(store: &Store) -> Result<IdIndex, EdgeError> {
    let mut ids: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT id FROM characters ORDER BY id", &[])? {
        ids.push(parse_id(&text(&row, 0, "id")?)?);
    }
    for row in store.query("SELECT org_id FROM orgs ORDER BY org_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "org_id")?)?);
    }
    for row in store.query(
        "SELECT instance_id FROM scope_instances ORDER BY instance_id",
        &[],
    )? {
        ids.push(parse_id(&text(&row, 0, "instance_id")?)?);
    }
    for row in store.query("SELECT module_id FROM rule_modules ORDER BY module_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "module_id")?)?);
    }
    for row in store.query("SELECT entry_id FROM rule_entries ORDER BY entry_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "entry_id")?)?);
    }
    for row in store.query("SELECT belief_id FROM beliefs ORDER BY belief_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "belief_id")?)?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

/// Validate one endpoint id: `char.*` or `org.*` domain grammar (§4.2).
/// EXISTENCE of both domains is checked by the caller (needs the store):
/// char endpoints at T2, org endpoints at T4 (D2).
fn check_endpoint_domain(id: &EntityId) -> Result<(), EdgeError> {
    match id.domain() {
        "char" | "org" => Ok(()),
        _ => Err(EdgeError::BadEndpoint {
            raw: id.as_str().to_string(),
        }),
    }
}

/// Validate one witness id: same `char.*`/`org.*` grammar as endpoints
/// (§4.2; char witness EXISTENCE is dangling-report territory only —
/// secondary knowledge refs are not write-gated).
fn check_witness_domain(id: &EntityId) -> Result<(), EdgeError> {
    match id.domain() {
        "char" | "org" => Ok(()),
        _ => Err(EdgeError::BadWitness {
            raw: id.as_str().to_string(),
        }),
    }
}

// --- create surface --------------------------------------------------------------

/// Whether a `belief.*` id resolves to a LIVE belief row (0008-T3 D4
/// create_edge gate). Retired beliefs are not in `beliefs`
/// (retirement deletes + tombstones), so retired-vs-missing at WRITE is
/// uniform with every other write gate.
fn belief_exists(store: &Store, id: &EntityId) -> Result<bool, EdgeError> {
    let rows = store.query(
        "SELECT belief_id FROM beliefs WHERE belief_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Create one typed relationship edge (§4.2; ids assigned by the caller —
/// this module validates, never generates). Validation order
/// (deterministic): id domain/kind-segment (`rel.edge.*`) → duplicate
/// guard → endpoint grammar + char/org liveness (org gate lands with
/// T4, D2) → `kind` grammar →
/// `visibility` parse → `scope_ref` grammar + live-scope-instance gate →
/// `belief_ref` grammar + live-belief-row gate (0008-T3 D4 — create-only:
/// `update_edge` never touches `belief_ref`, so the ref is write-once) →
/// witness grammar → INSERT. Relation `kind`s are registered data,
/// extensible by registration — grammar-checked, never hard-coded (§4.2).
#[allow(clippy::too_many_arguments)]
pub fn create_edge(
    store: &Store,
    id: &EntityId,
    label: &str,
    from: &EntityId,
    to: &EntityId,
    directed: bool,
    kind: &str,
    strength: Option<i64>,
    visibility: &str,
    scope_ref: Option<&EntityId>,
    belief_ref: Option<&EntityId>,
    believed_by: &[EntityId],
) -> Result<(), EdgeError> {
    if id.domain() != "rel" {
        return Err(EdgeError::BadDomain {
            raw: id.as_str().to_string(),
        });
    }
    if id.kind() != "edge" {
        return Err(EdgeError::BadKindSegment {
            raw: id.as_str().to_string(),
        });
    }
    if edge_exists(store, id)? {
        return Err(EdgeError::DuplicateEdge {
            id: id.as_str().to_string(),
        });
    }
    for endpoint in [from, to] {
        check_endpoint_domain(endpoint)?;
        // Endpoint liveness gate (§4.2; T4 D2): char endpoints resolve
        // against characters (T2), org endpoints against orgs (T4) —
        // both refuse as the single named `UnknownEndpoint`.
        let live = match endpoint.domain() {
            "char" => character_live(store, endpoint)?,
            "org" => org_live(store, endpoint)?,
            _ => true, // grammar already refused anything else
        };
        if !live {
            return Err(EdgeError::UnknownEndpoint {
                id: id.as_str().to_string(),
                endpoint: endpoint.as_str().to_string(),
            });
        }
    }
    if !crate::ids::is_word_segment(kind) {
        return Err(EdgeError::BadKind {
            raw: kind.to_string(),
        });
    }
    let Some(vis) = Visibility::parse(visibility) else {
        return Err(EdgeError::BadVisibility {
            raw: visibility.to_string(),
        });
    };
    if let Some(scope) = scope_ref {
        if scope.domain() != "scope" {
            return Err(EdgeError::BadScopeRef {
                raw: scope.as_str().to_string(),
            });
        }
        // Live scope-instance gate (§3.3; T2 `update_state` location
        // precedent — T2 update_state location gate is the named
        // precedent the brief cites).
        if store.get_scope_instance(scope.as_str())?.is_none() {
            return Err(EdgeError::UnknownScopeRef {
                id: id.as_str().to_string(),
                scope_ref: scope.as_str().to_string(),
            });
        }
    }
    if let Some(belief) = belief_ref {
        // Belief seam (§5; 0008-T3 D4): grammar + liveness — the ref
        // must resolve to a LIVE belief row. CREATE-ONLY gate:
        // [`update_edge`] never touches `belief_ref` (writes only
        // kind/strength), so the ref is write-once and the update path
        // needs no gate (risk 2 — if that ever changes, gate here too).
        // Retired-vs-missing at write is uniform with every other write
        // gate: a tombstoned belief is not in `beliefs` (retirement
        // deletes), same mechanism as a retired char endpoint.
        if belief.domain() != "belief" {
            return Err(EdgeError::BadBeliefRef {
                raw: belief.as_str().to_string(),
            });
        }
        if !belief_exists(store, belief)? {
            return Err(EdgeError::UnknownBeliefRef {
                id: id.as_str().to_string(),
                belief_ref: belief.as_str().to_string(),
            });
        }
    }
    for witness in believed_by {
        check_witness_domain(witness)?;
    }
    let witnesses: Vec<String> = believed_by.iter().map(|w| w.as_str().to_string()).collect();
    store.query(
        "INSERT INTO edges \
         (id, label, from_id, to_id, directed, kind, strength, visibility, \
          scope_ref, belief_ref, believed_by) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(id.as_str().to_string()),
            Value::Text(label.to_string()),
            Value::Text(from.as_str().to_string()),
            Value::Text(to.as_str().to_string()),
            Value::Integer(i64::from(directed)),
            Value::Text(kind.to_string()),
            strength.map_or(Value::Null, Value::Integer),
            Value::Text(vis.as_text().to_string()),
            scope_ref
                .map(|r| Value::Text(r.as_str().to_string()))
                .unwrap_or(Value::Null),
            belief_ref
                .map(|r| Value::Text(r.as_str().to_string()))
                .unwrap_or(Value::Null),
            Value::Text(
                serde_json::Value::Array(
                    witnesses
                        .into_iter()
                        .map(serde_json::Value::String)
                        .collect(),
                )
                .to_string(),
            ),
        ],
    )?;
    Ok(())
}
// --- row parsing (strict; corrupt rows refuse loudly) ----------------------------

/// Parse an `edges` row (column order fixed by [`SELECT_COLUMNS`]).
fn parse_edge_row(row: Row) -> Result<EdgeRecord, EdgeError> {
    let vis_raw = text(&row, 7, "visibility")?;
    let visibility = Visibility::parse(&vis_raw).ok_or_else(|| EdgeError::BadVisibility {
        raw: vis_raw.clone(),
    })?;
    Ok(EdgeRecord {
        id: parse_id(&text(&row, 0, "id")?)?,
        label: text(&row, 1, "label")?,
        from_id: parse_id(&text(&row, 2, "from_id")?)?,
        to_id: parse_id(&text(&row, 3, "to_id")?)?,
        directed: int(&row, 4, "directed")? != 0,
        kind: text(&row, 5, "kind")?,
        strength: opt_int(&row, 6, "strength")?,
        visibility,
        scope_ref: match opt_text(&row, 8, "scope_ref")? {
            Some(raw) => Some(parse_id(&raw)?),
            None => None,
        },
        belief_ref: match opt_text(&row, 9, "belief_ref")? {
            Some(raw) => Some(parse_id(&raw)?),
            None => None,
        },
        believed_by: parse_believed_by(&text(&row, 10, "believed_by")?)?,
    })
}

// --- read surface -------------------------------------------------------------------

/// Read one edge by id; `audience` `None` = GM view (no filtering),
/// `Some(audience)` hides `gm`-tagged edges ([`Visibility::
/// visible_to_audience`]; §1.6 "nothing secret by omission" — the layer
/// FILTERS, never deletes). Unknown id = `Ok(None)` (not an error).
pub fn get_edge(
    store: &Store,
    id: &EntityId,
    audience: Option<Visibility>,
) -> Result<Option<EdgeRecord>, EdgeError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM edges WHERE id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let record = parse_edge_row(row.clone())?;
    if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
        return Ok(None);
    }
    Ok(Some(record))
}

/// List edges under a structured filter ([`EdgeFilter`]; each `None`
/// field unconstrained, conjunctive), audience-filtered like [`get_edge`],
/// `ORDER BY id` (deterministic). The `endpoint` filter matches `char.*`
/// / `org.*` ids as `from_id` OR `to_id`.
pub fn list_edges(
    store: &Store,
    filter: &EdgeFilter,
    audience: Option<Visibility>,
) -> Result<Vec<EdgeRecord>, EdgeError> {
    let mut where_clauses: Vec<&str> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    if let Some(kind) = &filter.kind {
        where_clauses.push("kind = ?");
        params.push(Value::Text(kind.clone()));
    }
    if let Some(scope) = &filter.scope_ref {
        where_clauses.push("scope_ref = ?");
        params.push(Value::Text(scope.as_str().to_string()));
    }
    if let Some(endpoint) = &filter.endpoint {
        where_clauses.push("(from_id = ? OR to_id = ?)");
        params.push(Value::Text(endpoint.as_str().to_string()));
        params.push(Value::Text(endpoint.as_str().to_string()));
    }
    let sql = if where_clauses.is_empty() {
        format!("SELECT {SELECT_COLUMNS} FROM edges ORDER BY id")
    } else {
        format!(
            "SELECT {SELECT_COLUMNS} FROM edges WHERE {} ORDER BY id",
            where_clauses.join(" AND ")
        )
    };
    let rows = store.query(&sql, &params)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let record = parse_edge_row(row)?;
        if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
            continue;
        }
        out.push(record);
    }
    Ok(out)
}

// --- evolution (§4.2 dated history) ---------------------------------------------------

/// Next append slot for an edge's evolution history (MAX(seq)+1; 0 when
/// the edge has no history yet).
fn next_seq(store: &Store, id: &EntityId) -> Result<i64, EdgeError> {
    let rows = store.query(
        "SELECT COALESCE(MAX(seq), 0) FROM edge_evolution WHERE edge_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    let row = rows.first().ok_or_else(|| {
        EdgeError::Store(crate::store::StoreError::Sql(
            "edge_evolution MAX(seq) query returned no row".to_string(),
        ))
    })?;
    int(row, 0, "seq")
}

/// Update an edge's `kind`/`strength` AND append one dated
/// [`edge_evolution`] row per changed field (§4.2 "ties drift and decay...
/// history of a relationship is queryable"): `day` is the calendar day
/// count (i64; §3.4 date type at the DAL layer) — the Phase 5+ pipeline
/// calls this with the event's day so state change + history land as one
/// unit. Both fields `None` = named [`EdgeError::NoChange`] (an evolution
/// row requires at least one dated change); unknown edge = named
/// [`EdgeError::UnknownEdge`]. Changed-field gates as at create (`kind`
/// grammar); `strength` is typed (no range gate — §4.2 has no normative
/// scale). History completeness by construction: every DAL-level
/// kind/strength change is dated and queryable.
///
/// NOTE (0008-T3 D4 risk 2): `belief_ref` is WRITE-ONCE — gated at
/// [`create_edge`] (grammar + liveness) and never touched here (this
/// function writes only kind/strength). If a future change makes
/// `belief_ref` mutable, the existence gate must move here too.
pub fn update_edge(
    store: &Store,
    id: &EntityId,
    day: i64,
    kind: Option<&str>,
    strength: Option<i64>,
) -> Result<(), EdgeError> {
    if kind.is_none() && strength.is_none() {
        return Err(EdgeError::NoChange {
            id: id.as_str().to_string(),
        });
    }
    if !edge_exists(store, id)? {
        return Err(EdgeError::UnknownEdge {
            id: id.as_str().to_string(),
        });
    }
    if let Some(k) = kind
        && !crate::ids::is_word_segment(k)
    {
        return Err(EdgeError::BadKind { raw: k.to_string() });
    }
    let base = next_seq(store, id)?;
    // COALESCE keeps the stored column when the parameter is NULL —
    // `None` means "unchanged" at this layer (both-`None` already
    // refused above), never "set to NULL".
    store.query(
        "UPDATE edges SET kind = COALESCE(?, kind), strength = COALESCE(?, strength) \
         WHERE id = ?",
        &[
            kind.map(|k| Value::Text(k.to_string()))
                .unwrap_or(Value::Null),
            strength.map_or(Value::Null, Value::Integer),
            Value::Text(id.as_str().to_string()),
        ],
    )?;
    // One dated row per changed field (kind row first, then strength —
    // deterministic append order), each recording the NEW value of its
    // field and NULL for the other.
    let mut seq = base;
    if let Some(k) = kind {
        seq += 1;
        store.query(
            "INSERT INTO edge_evolution (edge_id, seq, day, kind, strength, note) \
             VALUES (?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(id.as_str().to_string()),
                Value::Integer(seq),
                Value::Integer(day),
                Value::Text(k.to_string()),
                Value::Null,
                Value::Null,
            ],
        )?;
    }
    if let Some(s) = strength {
        seq += 1;
        store.query(
            "INSERT INTO edge_evolution (edge_id, seq, day, kind, strength, note) \
             VALUES (?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(id.as_str().to_string()),
                Value::Integer(seq),
                Value::Integer(day),
                Value::Null,
                Value::Integer(s),
                Value::Null,
            ],
        )?;
    }
    Ok(())
}

/// The dated change history of one edge (§4.2), `ORDER BY seq` (per-edge
/// append order; deterministic). Unknown edge = empty vec (not an error —
/// an edge with no changes has no history).
pub fn evolution_for_edge(store: &Store, id: &EntityId) -> Result<Vec<EvolutionEntry>, EdgeError> {
    let rows = store.query(
        "SELECT edge_id, seq, day, kind, strength, note FROM edge_evolution \
         WHERE edge_id = ? ORDER BY seq",
        &[Value::Text(id.as_str().to_string())],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(EvolutionEntry {
            edge_id: parse_id(&text(&row, 0, "edge_id")?)?,
            seq: int(&row, 1, "seq")?,
            day: int(&row, 2, "day")?,
            kind: opt_text(&row, 3, "kind")?,
            strength: opt_int(&row, 4, "strength")?,
            note: opt_text(&row, 5, "note")?,
        });
    }
    Ok(out)
}
// --- retirement (§1.8/§4.2) --------------------------------------------------------

/// Retire an edge: DELETE the row + [`tombstone::add`] so later refs
/// classify Retired, never Missing (§1.8/§4.2 pattern — the T2
/// `retire_character` precedent; the brief's "retirement, not deletion"
/// names the SEMANTICS: tombstoned retirement reports as `retired`,
/// unlike a silent delete which would report `missing`). Evolution
/// history rows are kept (dated history stays queryable). Unknown id
/// refuses with [`EdgeError::UnknownEdge`] and mints NO tombstone —
/// otherwise a ref to a never-existent id would misclassify Retired
/// instead of Missing (§1.2).
pub fn retire_edge(store: &Store, id: &EntityId, reason: &str) -> Result<(), EdgeError> {
    if !edge_exists(store, id)? {
        return Err(EdgeError::UnknownEdge {
            id: id.as_str().to_string(),
        });
    }
    store.query(
        "DELETE FROM edges WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    tombstone::add(store, id, reason).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => EdgeError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => EdgeError::Id(e),
    })?;
    Ok(())
}

// --- recursive-CTE traversal (§4.2/§6.3 SqliteGraph pattern, first use in code) -----

/// Reachability walk from `root` over the plain-SQL edge table via
/// `WITH RECURSIVE` (§6.3 decision: derived views are queries, never
/// stored). Default (`respect_direction` = false): follow ANY edge
/// touching the current node, either direction — family-tree /
/// diplomacy-web shapes. `respect_direction` = true: on DIRECTED edges
/// only continue from the `from_id` side (walk along arrows — join
/// condition adds `AND (e.directed = 0 OR e.from_id = w.node)`).
///
/// Cycle protection: the recursive step accumulates visited path strings
/// (`','||node||','` and `','||edge_id||','`) and skips rows whose node
/// or edge already appears in the path (`instr` idiom) — bounded depth
/// AND finite on cycles. `kinds` is an optional whitelist of edge kinds
/// in the recursive step (an empty whitelist matches nothing). `max_depth`
/// is the caller-supplied hard bound (`w.depth < max_depth`). Result:
/// edges-only [`TraversalRow`]s `ORDER BY depth, edge_id`
/// (deterministic). Retired edges are absent (rows deleted +
/// tombstoned) — traversal never resurrects them.
pub fn traverse_from(
    store: &Store,
    root: &EntityId,
    kinds: Option<&[String]>,
    max_depth: u32,
    respect_direction: bool,
) -> Result<Vec<TraversalRow>, EdgeError> {
    // Empty whitelist matches no edge — short-circuit to a deterministic
    // empty result (an empty `IN ()` list is not valid SQL).
    if kinds.is_some_and(|ks| ks.is_empty()) {
        return Ok(Vec::new());
    }
    let root_text = root.as_str().to_string();
    let next_node = "CASE WHEN e.from_id = w.node THEN e.to_id ELSE e.from_id END";
    let mut sql = format!(
        "WITH RECURSIVE walk(node, edge_id, depth, npath, epath) AS (
            SELECT ?, '', 0, ',' || ? || ',', ''
            UNION ALL
            SELECT {next_node}, e.id, w.depth + 1,
                   w.npath || ({next_node}) || ',',
                   w.epath || e.id || ','
            FROM walk w
            JOIN edges e ON (e.from_id = w.node OR e.to_id = w.node)
            WHERE w.depth < ?
              AND instr(w.npath, ',' || ({next_node}) || ',') = 0
              AND instr(w.epath, ',' || e.id || ',') = 0"
    );
    // Placeholder order mirrors SQL text order: two seed values, then
    // the depth bound, then the kind whitelist (if any).
    let mut params: Vec<Value> = vec![
        Value::Text(root_text.clone()),
        Value::Text(root_text),
        Value::Integer(i64::from(max_depth)),
    ];
    if let Some(ks) = kinds {
        sql.push_str(" AND e.kind IN (");
        for (i, k) in ks.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push('?');
            params.push(Value::Text(k.clone()));
        }
        sql.push(')');
    }
    if respect_direction {
        sql.push_str(" AND (e.directed = 0 OR e.from_id = w.node)");
    }
    // Final select: join back to `edges` on the collected edge ids —
    // the CTE carries only (node, edge_id, depth, path guards); the seed
    // row's empty edge_id joins nothing, so it drops out automatically.
    sql.push_str(
        ") SELECT w.depth, w.edge_id, e.from_id, e.to_id, e.kind, e.strength \
         FROM walk w JOIN edges e ON e.id = w.edge_id \
         ORDER BY w.depth, w.edge_id",
    );
    let rows = store.query(&sql, &params)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(TraversalRow {
            depth: int(&row, 0, "depth")?,
            edge_id: parse_id(&text(&row, 1, "edge_id")?)?,
            from_id: parse_id(&text(&row, 2, "from_id")?)?,
            to_id: parse_id(&text(&row, 3, "to_id")?)?,
            kind: text(&row, 4, "kind")?,
            strength: opt_int(&row, 5, "strength")?,
        });
    }
    Ok(out)
}

// --- two-pass load-time dangling report (§1.2/§1.8) ---------------------------------

/// Pass-1 live set + pass-2 report (T2 `dangling_report` precedent): for
/// every edge row, refs = `from_id`/`to_id` char/org entries (org
/// entries join the union at T4, D2 — the orgs table is now resolvable),
/// plus `believed_by` char/org entries (same union; secondary knowledge
/// refs — dangling-only, never write-gated), `scope_ref` (scope
/// instances), and `belief_ref` (belief rows — the 0008-T3 D4 exclusion
/// REMOVED: belief storage now exists; retired ≠ missing via the
/// tombstone index — retired refs arise only from retirement AFTER edge
/// creation, the create gate being liveness-only). Resolved against the
/// union live id set (chars ∪ orgs ∪ scope instances ∪ rule
/// modules/entries ∪ beliefs) and the tombstone index — retired ≠
/// missing ([`crate::ids::find_dangling`]).
pub fn dangling_report(store: &Store) -> Result<crate::ids::DanglingReport, EdgeError> {
    let live = live_ref_ids(store)?;
    let mut refs: Vec<EntityId> = Vec::new();
    for row in store.query(
        "SELECT from_id, to_id, scope_ref, believed_by, belief_ref FROM edges ORDER BY id",
        &[],
    )? {
        for idx in [0usize, 1] {
            let id = parse_id(&text(
                &row,
                idx,
                if idx == 0 { "from_id" } else { "to_id" },
            )?)?;
            // Char AND org endpoint refs join the report (T4 D2 — the
            // orgs table is now resolvable; the grammar gate already
            // restricted endpoints to char.*/org.*).
            if id.domain() == "char" || id.domain() == "org" {
                refs.push(id);
            }
        }
        if let Some(raw) = opt_text(&row, 2, "scope_ref")? {
            refs.push(parse_id(&raw)?);
        }
        for witness in parse_believed_by(&text(&row, 3, "believed_by")?)? {
            // Org witnesses join at T4 too (D2: "dangling-only" = never
            // write-gated, but REPORTED — the same classification class
            // as char witnesses; §1.2 "never fatal, never silent").
            if witness.domain() == "char" || witness.domain() == "org" {
                refs.push(witness);
            }
        }
        if let Some(raw) = opt_text(&row, 4, "belief_ref")? {
            // Belief refs join the report at 0008-T3 (D4 — the old
            // exclusion is REMOVED; belief storage now exists).
            refs.push(parse_id(&raw)?);
        }
    }
    let tombstoned = tombstone::index(store).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => EdgeError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => EdgeError::Id(e),
    })?;
    Ok(ids::find_dangling(refs.iter(), &live, &tombstoned))
}
