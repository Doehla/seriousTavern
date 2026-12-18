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

use crate::FetchTool;

/// Fetch tools the `lore` MCP exposes (catalog only for now).
///
/// Names and purposes mirror the §8.3 catalog; structure only.
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![FetchTool {
        name: "lore_query",
        summary: "static + evolving lore records by ID/topic/scope \
                  anchor; visibility-filtered (§1.6) (§3.1)",
    }]
}
