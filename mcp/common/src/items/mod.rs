//! `items` MCP — fetch tools for the inventory (game_system.md §4.4,
//! §8.3 "Items").
//!
//! Fetch tools (READ/QUERY class only):
//!
//! - `inventory_query` — owned items by owner/scope; catalog-entry
//!   lookup by `item.catalog.*` ID (§4.4).
//!
//! NOT here: `item_transfer` — W (propose-write) tool whose
//! `request -> validate -> apply` path runs through the §9 pipeline at
//! the end of the loop, not MCP.
//!
//! Query path: [`query`] dispatches a tool name to a pure store query
//! over the §4.4 item state. Args and results are JSON; errors are
//! named ([`McpError`](crate::McpError)). The catalog
//! ([`fetch_tools`](super::FetchTool)) stays metadata — the transport
//! lists it and dispatches through this module.
//!
//! VISIBILITY: the inventory carries no visibility column (§4.4);
//! `inventory_query` takes no audience arg. Reads are unrestricted.

mod dal;
mod error;
mod types;

pub use dal::{get_catalog_item, list_catalog_items, list_owned_by_owner, list_owned_by_scope};
pub use error::ItemError;
pub use types::{CatalogItem, OwnedItem, Provenance};

use serde_json::{Value, json};

use crate::McpError;
use crate::shared::ids::ENTITY_ID_PATTERN;
use crate::shared::search::{NAME_FRAGMENT_RESULT_LIMIT, fragment_matches, opt_name_fragment};
use crate::shared::steer;
use crate::store::ReadOnlyStore;

use super::FetchTool;

/// Fetch tools the `items` MCP exposes.
///
/// Names and purposes mirror the §8.3 catalog.
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![FetchTool {
        name: "inventory_query",
        summary: "owned items by owner/scope; catalog-entry lookup by \
                  `item.catalog.*` ID (§4.4)",
        description: "owned items by owner/scope; catalog-entry lookup by \
                      `item.catalog.*` ID (§4.4) — catalog_id/owner_id/\
                      scope_ref are §1.2 ids (domain.kind.slug); \
                      catalog_id present: catalog-entry lookup; owned \
                      mode: exactly one of owner_id or scope_ref. \
                      With no id args, name_fragment searches catalog \
                      entries by case-insensitive name substring \
                      (bounded).",
        input_schema: json!({
            "type": "object",
            "properties": {
                // §1.2 id grammar (EntityId::parse at runtime —
                // catalog_id and, since 0015-T3, owner_id/scope_ref
                // all parse at the dispatch boundary via the steer
                // module; the DAL re-parse is an unreachable
                // backstop); pattern mirrors it. The grammar is
                // identical for all three, so the schema is truthful
                // for all three.
                "catalog_id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                "owner_id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                "scope_ref": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                // §8.2 name-fragment search (0015-T2): optional case-insensitive
                // substring filter (labels for char/org, catalog names for inventory,
                // id slug for narrative); list/search mode only — ignored when an id
                // arg is present. NOT an id param: no pattern (pattern-IFF pin).
                "name_fragment": { "type": "string" },
            },
            // Mode discrimination lives in the tool description
            // (catalog_id present → catalog lookup; owned mode →
            // exactly one of owner_id/scope_ref); mcp_common enforces
            // it at query time. Unknown args keys are ignored at
            // runtime (forward-compatible); additionalProperties:false
            // is advisory (rmcp never enforces — get_tool unoverridden).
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
        "inventory_query" => inventory_query(store, args),
        other => Err(McpError::UnknownTool {
            name: other.to_string(),
        }),
    }
}

// --- tools ---------------------------------------------------------------------------

/// `inventory_query`: two modes, discriminated by `catalog_id`:
///
/// - **catalog mode** (`catalog_id` present): single catalog-entry
///   lookup by `item.catalog.*` id; not-found is a named Query error.
/// - **owned mode** (no `catalog_id`): owned items for EXACTLY ONE of
///   `owner_id` or `scope_ref` (zero or both is a named InvalidArgs —
///   the mode must be unambiguous). Dispatch pre-parses the anchor ids
///   at the boundary so malformed ids are steered InvalidArgs like
///   every other id field (0015-T3); the DAL re-parse is an
///   unreachable backstop from this path.
///
/// With no id args, `name_fragment` (0015-T2) searches catalog entries
/// by case-insensitive name substring (bounded); absent both, owned-mode
/// validation applies as before. Unknown args keys are ignored
/// (forward-compatible).
fn inventory_query(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "inventory_query";
    let query_err = |message: String| McpError::Query {
        tool: TOOL,
        message,
    };
    // Present-but-wrong-typed `catalog_id` is named as such — it must
    // not silently fall through to the owned path (schedule_inspect
    // precedent).
    let catalog_id_arg = match args.get("catalog_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| McpError::InvalidArgs {
            tool: TOOL,
            message: "'catalog_id' must be a string".to_string(),
        })?),
    };
    if let Some(raw_id) = catalog_id_arg {
        let catalog_id = steer::invalid_id(TOOL, "catalog_id", raw_id)?;
        return match get_catalog_item(store, &catalog_id).map_err(|e| query_err(e.to_string()))? {
            Some(item) => Ok(catalog_item_json(&item)),
            None => Err(steer::not_found(
                TOOL,
                "catalog_id",
                format!("catalog item {raw_id} not found"),
            )),
        };
    }
    // Owned mode: exactly one of owner_id / scope_ref.
    let owner = opt_str(args, "owner_id", TOOL)?;
    let scope = opt_str(args, "scope_ref", TOOL)?;
    // 0015-T2 catalog search (no id args + fragment): the only
    // reachable combination that was an ERROR before T2, so every
    // pre-T2 arg combination keeps its byte-identical behavior.
    // (let-chain form of the design's nested if — identical
    // short-circuit semantics, required by clippy -D warnings.)
    if owner.is_none()
        && scope.is_none()
        && let Some(frag) = opt_name_fragment(args, TOOL)?
    {
        let items = list_catalog_items(store).map_err(|e| query_err(e.to_string()))?;
        let items: Vec<_> = items
            .into_iter()
            .filter(|c| fragment_matches(&c.name, &frag))
            .take(NAME_FRAGMENT_RESULT_LIMIT)
            .collect();
        return Ok(Value::Array(items.iter().map(catalog_item_json).collect()));
    }
    match (owner, scope) {
        (Some(raw_owner), None) => {
            // 0015-T3 (§3.4): dispatch pre-parses the anchor at the
            // boundary so a malformed id is a steered InvalidArgs like
            // every other id field; the DAL re-parse below is an
            // identical backstop for direct callers.
            steer::invalid_id(TOOL, "owner_id", &raw_owner)?;
            let items =
                list_owned_by_owner(store, &raw_owner).map_err(|e| query_err(e.to_string()))?;
            Ok(items.iter().map(owned_item_json).collect())
        }
        (None, Some(raw_scope)) => {
            steer::invalid_id(TOOL, "scope_ref", &raw_scope)?;
            let items =
                list_owned_by_scope(store, &raw_scope).map_err(|e| query_err(e.to_string()))?;
            Ok(items.iter().map(owned_item_json).collect())
        }
        (None, None) => Err(McpError::InvalidArgs {
            tool: TOOL,
            message: "owned mode requires exactly one of 'owner_id' or 'scope_ref'".to_string(),
        }),
        (Some(_), Some(_)) => Err(McpError::InvalidArgs {
            tool: TOOL,
            message: "owned mode requires exactly one of 'owner_id' or 'scope_ref', not both"
                .to_string(),
        }),
    }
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

// --- JSON shapes -------------------------------------------------------------------------

/// One catalog entry as JSON (§4.4 fields; ids as stable-id text).
fn catalog_item_json(item: &CatalogItem) -> Value {
    json!({
        "catalog_id": item.catalog_id.as_str(),
        "name": item.name,
        "description": item.description,
        "category": item.category,
        "resclass_ref": item.resclass_ref.as_ref().map(|r| r.as_str().to_string()),
        "properties": item.properties,
        "provenance": item.provenance.as_str(),
    })
}

/// One owned-item record as JSON (§4.4 fields; ids as stable-id text).
fn owned_item_json(item: &OwnedItem) -> Value {
    json!({
        "owned_id": item.owned_id.as_str(),
        "catalog_ref": item.catalog_ref.as_str(),
        "qty": item.qty,
        "owner_id": item.owner_id.as_str(),
        "scope_ref": item.scope_ref.as_ref().map(|r| r.as_str().to_string()),
    })
}
