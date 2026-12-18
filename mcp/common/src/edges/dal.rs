//! The edges DAL (§4.2): DDL, typed-relationship-edge CRUD with dated
//! evolution history, visibility-filtered reads, the recursive-CTE
//! reachability traversal (§6.3 SqliteGraph pattern — first use in code),
//! retirement via tombstone (§1.8), and the two-pass load-time dangling
//! report (§1.2). Free functions over `&ReadOnlyStore` (characters/dal.rs style) —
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

use crate::shared::ids::EntityId;
use crate::shared::visibility::Visibility;
use crate::store::ReadOnlyStore;
use doltlite::{Row, Value};

use super::error::EdgeError;
use super::types::{EdgeFilter, EdgeRecord, TraversalRow};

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

/// List edges under a structured filter ([`EdgeFilter`]; each `None`
/// field unconstrained, conjunctive), audience-filtered like [`get_edge`],
/// `ORDER BY id` (deterministic). The `endpoint` filter matches `char.*`
/// / `org.*` ids as `from_id` OR `to_id`.
pub fn list_edges(
    store: &ReadOnlyStore,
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
    store: &ReadOnlyStore,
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
