//! `orgs` MCP — fetch tools for organization records (game_system.md
//! §4.3, §8.3 "Orgs").
//!
//! Fetch tools (READ/QUERY class only):
//!
//! - `org_query` — org records, membership lists, cohesion level
//!   (§4.3).
//!
//! NOT here: `org_cohesion_update` — W (propose-write) tool whose
//! `request -> validate -> apply` path runs through the §9 pipeline at
//! the end of the loop, not MCP.
//!
//! Query path: [`query`] dispatches a tool name to a pure store query
//! over the §4.3 org state. Args and results are JSON; errors are
//! named ([`McpError`](crate::McpError)). The catalog
//! ([`fetch_tools`](super::FetchTool)) stays metadata — the transport
//! lists it and dispatches through this module.
//!
//! VISIBILITY: orgs carry a visibility column (§4.3), but `org_query`
//! exposes no audience arg — reads run GM-view (`None`); the audience
//! seam stays available at the DAL (`get_org`/`list_orgs` take an
//! audience) for when the catalog adds one. Membership order is the
//! stored order, verbatim (no re-sorting).

mod dal;
mod error;
mod types;

pub use dal::{get_org, list_orgs};
pub use error::OrgError;
pub use types::{CohesionInputs, CohesionPressure, Org, OrgStructure, Provenance, StockItem};

use serde_json::{Value, json};

use crate::McpError;
use crate::shared::ids::{ENTITY_ID_PATTERN, EntityId};
use crate::shared::search::{bounded, fragment_matches, opt_name_fragment};
use crate::shared::steer;
use crate::store::ReadOnlyStore;

use super::FetchTool;

/// Fetch tools the `orgs` MCP exposes.
///
/// Names and purposes mirror the §8.3 catalog.
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![FetchTool {
        name: "org_query",
        summary: "org records, membership lists, cohesion level (§4.3)",
        description: "org records, membership lists, cohesion level (§4.3) \
                      — org_id is a §1.2 id (domain.kind.slug); omit it \
                      to list all orgs (the way to discover ids), or pass \
                      one to get a single record. \
                      name_fragment narrows the list by case-insensitive \
                      label substring (bounded).",
        input_schema: json!({
            "type": "object",
            "properties": {
                // §1.2 id grammar (EntityId::parse at runtime —
                // org_query); pattern mirrors it.
                "org_id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                // §8.2 name-fragment search (0015-T2): optional case-insensitive
                // substring filter (labels for char/org, catalog names for inventory,
                // id slug for narrative); list/search mode only — ignored when an id
                // arg is present. NOT an id param: no pattern (pattern-IFF pin).
                "name_fragment": { "type": "string" },
            },
            // No required args: org_id absent → the full ordered list;
            // present → get-by-id. Unknown args keys are ignored at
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
        "org_query" => org_query(store, args),
        other => Err(McpError::UnknownTool {
            name: other.to_string(),
        }),
    }
}

// --- tools ---------------------------------------------------------------------------

/// `org_query`: get-by-id when `org_id` is given (single object;
/// not-found is a named Query error), the full ordered list otherwise
/// (mirrors the DAL get/list surface, GM view). In list mode
/// `name_fragment` narrows the ordered list by case-insensitive label
/// substring (bounded; 0015-T2) — ignored when `org_id` is given.
/// Unknown args keys are ignored (forward-compatible).
fn org_query(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "org_query";
    let query_err = |message: String| McpError::Query {
        tool: TOOL,
        message,
    };
    // Present-but-wrong-typed `org_id` is named as such — it must not
    // silently fall through to the list path (schedule_inspect
    // precedent).
    let org_id_arg = match args.get("org_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| McpError::InvalidArgs {
            tool: TOOL,
            message: "'org_id' must be a string".to_string(),
        })?),
    };
    if let Some(raw_id) = org_id_arg {
        let org_id = steer::invalid_id(TOOL, "org_id", raw_id)?;
        return match get_org(store, &org_id, None).map_err(|e| query_err(e.to_string()))? {
            Some(org) => Ok(org_json(&org)),
            None => Err(steer::not_found(
                TOOL,
                "org_id",
                format!("org {raw_id} not found"),
            )),
        };
    }
    let mut orgs = list_orgs(store, None).map_err(|e| query_err(e.to_string()))?;
    // 0015-T2 name-fragment search (list mode only; gated — the
    // absent-param path runs byte-identical to today).
    if let Some(frag) = opt_name_fragment(args, TOOL)? {
        orgs.retain(|o| fragment_matches(&o.label, &frag));
        orgs = bounded(orgs);
    }
    Ok(orgs.iter().map(org_json).collect())
}

// --- JSON shapes -------------------------------------------------------------------------

/// Id list as stable-id text (membership keeps the stored order
/// verbatim — no re-sorting).
fn id_list(ids: &[EntityId]) -> Vec<Value> {
    ids.iter().map(|i| json!(i.as_str())).collect()
}

/// One org record as JSON (§4.3 fields; ids as stable-id text; typed
/// blobs hand-rolled to match their stored shapes).
fn org_json(org: &Org) -> Value {
    json!({
        "id": org.id.as_str(),
        "kind": org.kind,
        "label": org.label,
        "purpose": org.purpose,
        "provenance": org.provenance.as_str(),
        "archetype_ref": org.archetype_ref.as_ref().map(|r| r.as_str().to_string()),
        "scope_ref": org.scope_ref.as_ref().map(|r| r.as_str().to_string()),
        "visibility": org.visibility.as_text(),
        "structure": structure_json(&org.structure),
        "membership": id_list(&org.membership),
        "cohesion_inputs": cohesion_inputs_json(&org.cohesion_inputs),
        "cohesion_level": org.cohesion_level,
    })
}

/// The structure blob (§4.3): leadership refs + office slot → holder
/// map.
fn structure_json(structure: &OrgStructure) -> Value {
    json!({
        "leadership": id_list(&structure.leadership),
        "offices": structure
            .offices
            .iter()
            .map(|(slot, holder)| (slot.clone(), json!(holder.as_str())))
            .collect::<serde_json::Map<String, Value>>(),
    })
}

/// The cohesion-input blob (§4.3/D3): stored inputs only — stock,
/// conflicts, pressure refs, and reputation refs.
fn cohesion_inputs_json(inputs: &CohesionInputs) -> Value {
    json!({
        "stock": inputs
            .stock
            .iter()
            .map(|s| json!({"ref": s.item_ref.as_str(), "qty": s.qty}))
            .collect::<Vec<_>>(),
        "conflicts": id_list(&inputs.conflicts),
        "pressure": {
            "events": id_list(&inputs.pressure.events),
            "scopes": id_list(&inputs.pressure.scopes),
        },
        "rep": id_list(&inputs.rep),
    })
}
