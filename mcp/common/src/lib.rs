//! `mcp-common` — the shared MCP library crate (0011-T2): the eight
//! game-domain MCP query implementations, their fetch-tool catalogs, the
//! named [`McpError`] seam, and the hardcoded read-only store view
//! ([`ReadOnlyStore`]) they query over.
//!
//! Self-contained by design: this crate never depends on the server
//! crate — query impls read the store file directly through
//! [`ReadOnlyStore`], so standalone MCP server crates (later 0011
//! tickets) can depend on it without dragging the harness along.
//!
//! Seam only: no protocol transport yet (rmcp lands with the per-domain
//! server crates). Per game_system.md §8.2 this module only ever hosts
//! the READ/QUERY class — pure reads, no side effects.

pub mod calendar;
pub mod characters;
pub mod edges;
pub mod items;
pub mod lore;
pub mod narrative;
pub mod orgs;
pub mod rules;
pub mod shared;
pub mod store;

use std::fmt;

/// A fetch tool exposed through MCP.
///
/// Metadata only until the domain state it queries exists; the seam
/// fixes the shape every MCP speaks: a snake_case name (§1.2 style)
/// and a one-line purpose mirroring the §8.3 catalog entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchTool {
    /// snake_case tool name (e.g. `lore_query`).
    pub name: &'static str,
    /// One-line purpose, mirroring the §8.3 catalog entry.
    pub summary: &'static str,
}

/// Error for the MCP seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpError {
    /// The named tool is not registered.
    UnknownTool { name: String },
    /// Args missing, wrong-typed, or out of range for the named tool.
    InvalidArgs { tool: &'static str, message: String },
    /// The query itself failed for the named tool: no state, not found,
    /// or a store/domain error (message carries the domain error).
    Query { tool: &'static str, message: String },
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            McpError::UnknownTool { name } => {
                write!(f, "unknown MCP tool: {name}")
            }
            McpError::InvalidArgs { tool, message } => {
                write!(f, "invalid args for MCP tool {tool}: {message}")
            }
            McpError::Query { tool, message } => {
                write!(f, "MCP query {tool} failed: {message}")
            }
        }
    }
}

impl std::error::Error for McpError {}

pub use store::ReadOnlyStore;

/// The full MCP tool catalog: every domain's fetch tools, concatenated in
/// the pinned order (0011-T2) — lore, calendar, rules, characters, edges,
/// orgs, items, narrative; 15 names total.
///
/// This is the 15-name invariant the per-domain MCP server crates (T3/T4)
/// serve the union of; the order pinned here is the contract.
pub fn fetch_tools() -> Vec<FetchTool> {
    let mut tools = lore::fetch_tools();
    tools.extend(calendar::fetch_tools());
    tools.extend(rules::fetch_tools());
    tools.extend(characters::fetch_tools());
    tools.extend(edges::fetch_tools());
    tools.extend(orgs::fetch_tools());
    tools.extend(items::fetch_tools());
    tools.extend(narrative::fetch_tools());
    tools
}

#[cfg(test)]
mod tests {
    use super::fetch_tools;

    /// The 15-name invariant (0011-T2): the aggregate catalog pins every
    /// served name in the pinned order. Exact §8.3 name sets — future
    /// renames must track the catalog. (Moves verbatim from the retired
    /// server-side `mcp::tests::mcp_submodules_advertise_their_fetch_tools`,
    /// now asserted against the aggregate fn.)
    #[test]
    fn aggregate_catalog_pins_the_15_names_in_order() {
        let names: Vec<&str> = fetch_tools().iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            vec![
                "lore_query",
                "calendar_read_date",
                "event_list_for_day",
                "event_history_query",
                "event_schedule_inspect",
                "rule_fetch_applicable",
                "tracker_read",
                "char_query",
                "edge_query",
                "org_query",
                "inventory_query",
                "arc_query",
                "thread_query",
                "belief_query",
                "rep_query",
            ]
        );
    }
}
