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
//! No implementation yet: lore state does not exist in code yet
//! (§3.1 is design-complete, unimplemented).

use super::FetchTool;

/// Fetch tools the `lore` MCP will expose once lore state exists.
///
/// Names and purposes mirror the §8.3 catalog; structure only.
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![FetchTool {
        name: "lore_query",
        summary: "static + evolving lore records by ID/topic/scope \
                  anchor; visibility-filtered (§1.6) (§3.1)",
    }]
}
