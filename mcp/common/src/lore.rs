//! `lore` MCP — fetch tools for lore records (game_system.md §3.1,
//! §8.3 "Lore").
//!
//! Planned fetch tools (READ/QUERY class only):
//!
//! - `lore_query` — static + evolving lore records by ID/topic/scope
//!   anchor; visibility-filtered (§1.6) (§3.1).
//!
//! NOT here: `lore_propose_edit` — a W (propose-write) tool whose
//! `request -> validate -> apply` path runs through the §9 pipeline at
//! the end of the loop, not MCP.
//!
//! No query implementation yet: lore store state landed in 0006
//! (server crate `store::lore`); `lore_query` stays name-only until the
//! §1.6 visibility/audience wiring lands with the pipeline work
//! (Phase 3+).

use serde_json::json;

use crate::FetchTool;

/// Fetch tools the `lore` MCP exposes (catalog only for now).
///
/// Names and purposes mirror the §8.3 catalog; structure only.
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![FetchTool {
        name: "lore_query",
        summary: "static + evolving lore records by ID/topic/scope \
                  anchor; visibility-filtered (§1.6) (§3.1)",
        // Availability note (0015-T1 §6): the summary promises
        // ID/topic/scope params that don't exist yet (name-only catalog
        // entry until the §1.6 wiring lands); the note quotes the
        // guaranteed error text and is the removal contract for the
        // future implementation ticket. If the mcp-lore bin's
        // LORE_QUERY_NOT_IMPLEMENTED text ever changes, this note and
        // the crate-root `lore_query_description_states_the_deferral`
        // pin must change in the same commit.
        description: "static + evolving lore records by ID/topic/scope \
                      anchor; visibility-filtered (§1.6) (§3.1) — NOT \
                      YET IMPLEMENTED (recorded §1.6 deferral): every \
                      call fails with \"MCP query lore_query failed: not \
                      implemented until the §1.6 visibility/audience \
                      wiring lands (name-only catalog entry)\"; do not \
                      spend a call on it until a future catalog update \
                      removes this note.",
        // Empty object, unchanged: no query impl yet, so there is no
        // runtime arg validation to mirror, and the §8.3 entry's
        // "ID/topic/scope" prose does not pin JSON arg names (mirroring
        // invented names would fabricate a contract). The real schema
        // lands with the query impl. Advisory — rmcp never enforces
        // (get_tool unoverridden).
        input_schema: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        }),
    }]
}
