//! `edges` MCP — fetch tools for relationship edges (game_system.md
//! §4.2, §8.3 "Edges").
//!
//! Fetch tools (READ/QUERY class only):
//!
//! - `edge_query` — relationship edges and derived views (family trees,
//!   diplomacy webs) via recursive CTEs over the edge table (§4.2,
//!   §6.3).
//!
//! NOT here: `edge_upsert_retire` — W (propose-write) tool whose
//! `request -> validate -> apply` path runs through the §9 pipeline at
//! the end of the loop, not MCP.
//!
//! Query path: [`query`] dispatches a tool name to a pure store query
//! over the §4.2 edge state. Args and results are JSON; errors are
//! named ([`McpError`](crate::McpError)). The catalog
//! ([`fetch_tools`](super::FetchTool)) stays metadata — the transport
//! lists it and dispatches through this module.
//!
//! VISIBILITY: edges carry a visibility column (§4.2), but `edge_query`
//! exposes no audience arg — derived views are GM-facing tooling (§6.3),
//! and the brief's §8.3 entry names no visibility parameter. Reads run
//! GM-view (`None`); the audience seam stays available at the DAL
//! (`list_edges` takes an audience) for when the catalog adds one.

mod dal;
mod error;
mod types;

pub use dal::{list_edges, traverse_from};
pub use error::EdgeError;
pub use types::{EdgeFilter, EdgeRecord, EvolutionEntry, TraversalRow};

use serde_json::{Value, json};

use crate::McpError;
use crate::shared::ids::{ENTITY_ID_PATTERN, EntityId};
use crate::shared::steer;
use crate::store::ReadOnlyStore;

use super::FetchTool;

/// Default traversal depth for derived views (§6.3): shallow by
/// default; callers may raise it via `max_depth`.
const DEFAULT_MAX_DEPTH: u32 = 3;

/// Fetch tools the `edges` MCP exposes.
///
/// Names and purposes mirror the §8.3 catalog.
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![FetchTool {
        name: "edge_query",
        summary: "relationship edges and derived views (family trees, \
                  diplomacy webs) via recursive CTEs over the edge table \
                  (§4.2, §6.3)",
        description: "relationship edges and derived views (family trees, \
                      diplomacy webs) via recursive CTEs over the edge \
                      table (§4.2, §6.3) — root/from/to are §1.2 ids \
                      (domain.kind.slug); no root: list/filter mode (the \
                      way to discover ids); root present: derived-view \
                      walk from the root node.",
        input_schema: json!({
            "type": "object",
            "properties": {
                // §1.2 id grammar (EntityId::parse at runtime —
                // parse_id); pattern mirrors it.
                "root": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                "from": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                "to": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                "kind": { "type": "string" },
                "kinds": { "type": "array", "items": { "type": "string" } },
                "max_depth": { "type": "integer", "minimum": 0 },
            },
            // No required args: `root` present routes to the derived
            // view, absent to list/filter mode (the discrimination
            // lives in the tool description + query-time routing).
            // `from`==`to` degenerates to an endpoint filter; both are
            // runtime semantics the schema cannot express. Unknown args
            // keys are ignored at runtime (forward-compatible);
            // additionalProperties:false is advisory (rmcp never
            // enforces — get_tool unoverridden).
            "additionalProperties": false,
        }),
    }]
}

// --- dispatch ----------------------------------------------------------------------

/// Query dispatch (§8.3): tool name → pure store query → JSON result.
/// Unknown names are a named error; the W-class tool lives in the §9
/// pipeline, never here.
pub fn query(tool: &str, store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    match tool {
        "edge_query" => edge_query(store, args),
        other => Err(McpError::UnknownTool {
            name: other.to_string(),
        }),
    }
}

// --- tools ---------------------------------------------------------------------------

/// `edge_query`: two modes, discriminated by `root`:
///
/// - **list/filter mode** (no `root`): optional `from`/`to`/`kind`
///   filters over the edge table. A single endpoint filter is
///   direction-agnostic (edges *touching* the id, DAL `endpoint`
///   semantics); both endpoints given and different resolves as
///   from→to. Result: the matching edge records, ordered by id.
/// - **derived-view mode** (`root` present): a recursive CTE walk from
///   the root node (§6.3), `respect_direction = false` (undirected
///   reachability — family trees/diplomacy webs do not care which way
///   an edge was authored). Optional `kinds` whitelist (string array;
///   empty = no edges) and `max_depth` (integer, default 3). Result:
///   traversal rows in depth order.
///
/// Unknown args keys are ignored (forward-compatible).
fn edge_query(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    if args.get("root").is_some_and(|v| !v.is_null()) {
        return derived_view(store, args);
    }
    list_mode(store, args)
}

/// List/filter mode: `from`/`to`/`kind` → [`list_edges`], GM view.
fn list_mode(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "edge_query";
    let kind = opt_str(args, "kind", TOOL)?;
    let from = opt_str(args, "from", TOOL)?;
    let to = opt_str(args, "to", TOOL)?;
    let mut filter = EdgeFilter {
        kind,
        scope_ref: None,
        endpoint: None,
    };
    match (from, to) {
        (Some(raw_from), Some(raw_to)) => {
            let from_id = parse_id(TOOL, "from", &raw_from)?;
            let to_id = parse_id(TOOL, "to", &raw_to)?;
            if from_id == to_id {
                // Degenerate: edges touching the id from both ends.
                filter.endpoint = Some(from_id);
            } else {
                // DAL `endpoint` is direction-agnostic ("touching");
                // anchor on `from` and filter `to_id` client-side so
                // the pair resolves strictly from→to.
                filter.endpoint = Some(from_id);
                let records = list_edges(store, &filter, None).map_err(|e| McpError::Query {
                    tool: TOOL,
                    message: e.to_string(),
                })?;
                return Ok(records
                    .iter()
                    .filter(|r| r.to_id == to_id)
                    .map(edge_json)
                    .collect());
            }
        }
        (Some(raw_from), None) => filter.endpoint = Some(parse_id(TOOL, "from", &raw_from)?),
        (None, Some(raw_to)) => filter.endpoint = Some(parse_id(TOOL, "to", &raw_to)?),
        (None, None) => {}
    }
    let records = list_edges(store, &filter, None).map_err(|e| McpError::Query {
        tool: TOOL,
        message: e.to_string(),
    })?;
    Ok(records.iter().map(edge_json).collect())
}

/// Derived-view mode: recursive CTE walk from `root` (§6.3).
fn derived_view(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "edge_query";
    let raw_root =
        args.get("root")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::InvalidArgs {
                tool: TOOL,
                message: "'root' must be a string".to_string(),
            })?;
    let root = parse_id(TOOL, "root", raw_root)?;
    // Optional kinds whitelist: array of strings; empty array matches
    // no edge (the DAL short-circuits it to an empty result).
    let kinds = match args.get("kinds") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut parsed = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                let raw = item.as_str().ok_or_else(|| McpError::InvalidArgs {
                    tool: TOOL,
                    message: format!("'kinds[{i}]' must be a string"),
                })?;
                parsed.push(raw.to_string());
            }
            Some(parsed)
        }
        _ => {
            return Err(McpError::InvalidArgs {
                tool: TOOL,
                message: "'kinds' must be an array of strings".to_string(),
            });
        }
    };
    let max_depth = match args.get("max_depth") {
        None | Some(Value::Null) => DEFAULT_MAX_DEPTH,
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| McpError::InvalidArgs {
                tool: TOOL,
                message: "'max_depth' must be a non-negative integer".to_string(),
            })?;
            u32::try_from(n).map_err(|_| McpError::InvalidArgs {
                tool: TOOL,
                message: "'max_depth' out of range".to_string(),
            })?
        }
    };
    // Undirected reachability: family trees/diplomacy webs do not care
    // which way an edge was authored (§6.3 derived views).
    let rows = traverse_from(store, &root, kinds.as_deref(), max_depth, false).map_err(|e| {
        McpError::Query {
            tool: TOOL,
            message: e.to_string(),
        }
    })?;
    Ok(rows.iter().map(traversal_row_json).collect())
}

// --- arg parsing ---------------------------------------------------------------------

/// Optional string arg: absent/null → `None`; string → clone; anything
/// else is a named InvalidArgs (calendar precedent).
fn opt_str(args: &Value, field: &str, tool: &'static str) -> Result<Option<String>, McpError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => Ok(Some(raw.clone())),
        _ => Err(McpError::InvalidArgs {
            tool,
            message: format!("'{field}' must be a string"),
        }),
    }
}

/// Parse a stable id arg; malformed ids are named InvalidArgs carrying
/// the §8.2 recovery action (0015-T3 steer single-source).
fn parse_id(tool: &'static str, field: &'static str, raw: &str) -> Result<EntityId, McpError> {
    steer::invalid_id(tool, field, raw)
}

// --- JSON shapes -------------------------------------------------------------------------

/// One edge record as JSON (§4.2 fields; ids as stable-id text).
fn edge_json(record: &EdgeRecord) -> Value {
    json!({
        "id": record.id.as_str(),
        "label": record.label,
        "from_id": record.from_id.as_str(),
        "to_id": record.to_id.as_str(),
        "directed": record.directed,
        "kind": record.kind,
        "strength": record.strength,
        "visibility": record.visibility.as_text(),
        "scope_ref": record.scope_ref.as_ref().map(|r| r.as_str().to_string()),
        "belief_ref": record.belief_ref.as_ref().map(|r| r.as_str().to_string()),
        "believed_by": record
            .believed_by
            .iter()
            .map(|b| b.as_str().to_string())
            .collect::<Vec<_>>(),
    })
}

/// One traversal row as JSON (§6.3 derived view; depth-ordered).
fn traversal_row_json(row: &TraversalRow) -> Value {
    json!({
        "depth": row.depth,
        "edge_id": row.edge_id.as_str(),
        "from_id": row.from_id.as_str(),
        "to_id": row.to_id.as_str(),
        "kind": row.kind,
        "strength": row.strength,
    })
}
