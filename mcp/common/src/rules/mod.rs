//! `rules` MCP — fetch tools for the rule repository (game_system.md
//! §3.2, §8.3 "Rules & checks").
//!
//! Fetch tools (READ/QUERY class only):
//!
//! - `rule_fetch_applicable` — fetch rule modules/checks applicable to
//!   the current context (§3.2). Phase 2 has no scene/simulation
//!   context, so "applicable" resolves to the manifest's ruleset
//!   selection (`selections.ruleset`) + its entries; provenance marks
//!   baseline vs campaign-authored content (§3.2).
//! - `tracker_read` — hard-stat tracker values keyed by `rule.tracker.*`
//!   IDs (§3.2, §4.1). The 2026-12-12 clarification reframes it as a
//!   character-state lookup (§4.1), so the implementation is hosted in
//!   the `characters` MCP (`query_tracker_read`) while the NAME stays
//!   pinned here (§3.2 position); dispatch delegates across.
//!
//! NOT here: `check_perform`, `tracker_update` — W (propose-write)
//! tools whose `request -> validate -> apply` path runs through the §9
//! pipeline at the end of the loop, not MCP.
//!
//! Query path: [`query`] dispatches a tool name to a pure store query
//! over the §3.2 rule state (rules module handle surface). Args and
//! results are JSON; errors are named ([`McpError`](crate::McpError)).
//! The catalog ([`fetch_tools`](super::FetchTool)) stays metadata — the
//! transport lists it and dispatches through this module.

mod dal;
mod error;
mod types;

pub use dal::{get_entry, get_module, list_entries_by_module};
pub use error::RulesError;
pub use types::{Provenance, RuleEntry, RuleKind, RuleModule};

use serde_json::{Value, json};

use crate::McpError;
use crate::shared::ids::{ENTITY_ID_PATTERN, EntityId};
use crate::shared::manifest::manifest_get;
use crate::store::ReadOnlyStore;

use super::FetchTool;

/// Fetch tools the `rules` MCP exposes.
///
/// Names and purposes mirror the §8.3 catalog.
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![
        FetchTool {
            name: "rule_fetch_applicable",
            summary: "fetch rule modules/checks applicable to the current \
                      context (§3.2)",
            description: "fetch rule modules/checks applicable to the current \
                          context (§3.2)",
            input_schema: json!({
                "type": "object",
                "properties": {},
                // No required args; unknown keys ignored (forward-compatible,
                // mcp_common fetch_applicable). "Applicable" resolves to the
                // manifest's ruleset selection + its entries — no scene
                // context exists yet (Phase 2).
                "additionalProperties": false,
            }),
        },
        FetchTool {
            name: "tracker_read",
            summary: "hard-stat tracker values keyed by rule.tracker.* \
                      IDs (§3.2, §4.1)",
            description: "hard-stat tracker values keyed by rule.tracker.* \
                          IDs (§3.2, §4.1) — character_id and tracker_id \
                          are both required §1.2 ids (domain.kind.slug); \
                          tracker_id must be a live rule.tracker.* entry. \
                          Discover character ids via char_query (omit \
                          char_id to list) and tracker ids via \
                          rule_fetch_applicable.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    // §1.2 id grammar (EntityId::parse at runtime —
                    // query_tracker_read required_id); pattern mirrors it.
                    "character_id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                    "tracker_id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                },
                "required": ["character_id", "tracker_id"],
                // Both args required strings (query_tracker_read:
                // "missing or non-string '<field>'"); the §1.2 id grammar
                // and the live-tracker/character checks are runtime-only.
                "additionalProperties": false,
            }),
        },
    ]
}

// --- dispatch ----------------------------------------------------------------------

/// Query dispatch (§8.3): tool name → pure store query → JSON result.
/// Unknown names are a named error; the W-class tools live in the §9
/// pipeline, never here.
pub fn query(tool: &str, store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    match tool {
        "rule_fetch_applicable" => fetch_applicable(store, args),
        // The NAME stays pinned here (§3.2 position); the 2026-12-12
        // clarification reframes tracker values as §4.1 character state,
        // so the implementation is hosted in the characters MCP and
        // dispatched across (§8.3).
        "tracker_read" => crate::characters::query_tracker_read(store, args),
        other => Err(McpError::UnknownTool {
            name: other.to_string(),
        }),
    }
}

// --- tools ---------------------------------------------------------------------------

/// `rule_fetch_applicable`: the rule modules/checks applicable to the
/// current context (§3.2). Phase 2 resolves "applicable" to the
/// manifest's ruleset selection + its entries — no scene/simulation
/// context exists yet. Results carry module grouping (a one-element
/// `modules` array — stable shape for future multi-module applicability)
/// and resolved refs (stable `rule.*` ids as text; the apply-time gate
/// §1.2 keeps table refs live). No required args; unknown keys are
/// ignored (forward-compatible).
fn fetch_applicable(store: &ReadOnlyStore, _args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "rule_fetch_applicable";
    let query_err = |message: String| McpError::Query {
        tool: TOOL,
        message,
    };
    let selected = manifest_get(store, "selections.ruleset")
        .map_err(|e| query_err(e.to_string()))?
        .ok_or_else(|| query_err("no ruleset selected".to_string()))?;
    let module_id = EntityId::parse(&selected)
        .map_err(|e| query_err(format!("stored ruleset id invalid: {e}")))?;
    let module = get_module(store, &module_id)
        .map_err(|e| query_err(e.to_string()))?
        .ok_or_else(|| query_err(format!("ruleset {module_id} not declared")))?;
    let entries =
        list_entries_by_module(store, &module_id).map_err(|e| query_err(e.to_string()))?;
    Ok(json!({
        "ruleset": module_id.as_str(),
        "modules": [module_json(&module, &entries)],
    }))
}

// --- JSON shapes -------------------------------------------------------------------------

/// One rule module with its entries (§3.2 fields; ids/kinds/provenance
/// as their stored text forms via `as_str()`).
fn module_json(module: &RuleModule, entries: &[RuleEntry]) -> Value {
    json!({
        "module_id": module.module_id.as_str(),
        "label": module.label,
        "provenance": module.provenance.as_str(),
        "entries": entries.iter().map(entry_json).collect::<Vec<_>>(),
    })
}

/// One rule entry (§3.2 fields; refs resolved to stable-id text).
fn entry_json(entry: &RuleEntry) -> Value {
    json!({
        "entry_id": entry.entry_id.as_str(),
        "kind": entry.kind.as_str(),
        "refs": entry
            .refs
            .iter()
            .map(|r| r.as_str().to_string())
            .collect::<Vec<_>>(),
        "body": entry.body,
        "provenance": entry.provenance.as_str(),
    })
}
