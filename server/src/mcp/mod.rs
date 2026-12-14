//! MCP — Model Context Protocol module.
//!
//! MCP tools are fetch/read tools: the model pulls lore, calendar, and
//! other context while moving through the pipeline. Per game_system.md
//! §8.2 this module only ever hosts the READ/QUERY class — pure reads,
//! no side effects. The W (propose-write) `request -> validate -> apply`
//! path is NOT MCP: it applies changes at the end of the loop via the
//! §9 pipeline.
//!
//! Structure for now: the common tool seam (tool shape, registry, named
//! error) plus one subdirectory per MCP. No protocol transport yet; the
//! calendar, rules, characters, edges, orgs, and items MCPs carry query
//! paths (§8.3 read tools over store state) — each domain module exposes
//! a `query(tool, store, args)` entry point ([`QueryHandler`] pins the
//! per-tool handler shape); the lore MCP is still catalog-only.

pub mod calendar;
pub mod characters;
pub mod edges;
pub mod items;
pub mod lore;
pub mod narrative;
pub mod orgs;
pub mod rules;

use std::fmt;

use crate::store::Store;

/// The seam's query shape (§8.2 READ/QUERY class): a pure read taking the
/// store and the tool's JSON args, returning JSON. Fn pointer (not
/// closure) — handlers stay stateless and deterministic; the future
/// transport owns sessions, handlers own queries.
pub type QueryHandler = fn(&Store, &serde_json::Value) -> Result<serde_json::Value, McpError>;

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

/// Registry of fetch tools shared by all MCPs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Registry {
    tools: Vec<FetchTool>,
}

impl Registry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a fetch tool to the registry. First registration wins: a later
    /// tool with the same name is stored but unreachable via [`Registry::get`].
    pub fn register(&mut self, tool: FetchTool) {
        self.tools.push(tool);
    }

    /// Look up a tool by name.
    pub fn get(&self, name: &str) -> Result<&FetchTool, McpError> {
        self.tools
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(|| McpError::UnknownTool {
                name: name.to_string(),
            })
    }

    /// All registered fetch tools, in registration order.
    pub fn tools(&self) -> &[FetchTool] {
        &self.tools
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &'static str) -> FetchTool {
        FetchTool {
            name,
            summary: "test tool",
        }
    }

    #[test]
    fn registry_lookup_round_trips() {
        let mut reg = Registry::new();
        reg.register(tool("lore_query"));
        assert_eq!(reg.get("lore_query").unwrap().name, "lore_query");
        assert_eq!(reg.tools().len(), 1);
    }

    #[test]
    fn unknown_tool_is_a_named_error() {
        let reg = Registry::new();
        assert_eq!(
            reg.get("nope"),
            Err(McpError::UnknownTool {
                name: "nope".to_string()
            })
        );
    }

    #[test]
    fn mcp_submodules_advertise_their_fetch_tools() {
        // Exact §8.3 name sets: future renames must track the catalog.
        let lore_names: Vec<&str> = lore::fetch_tools().iter().map(|t| t.name).collect();
        assert_eq!(lore_names, vec!["lore_query"]);
        let calendar_names: Vec<&str> = calendar::fetch_tools().iter().map(|t| t.name).collect();
        assert_eq!(
            calendar_names,
            vec![
                "calendar_read_date",
                "event_list_for_day",
                "event_history_query",
                "event_schedule_inspect",
            ]
        );
        let rules_names: Vec<&str> = rules::fetch_tools().iter().map(|t| t.name).collect();
        assert_eq!(rules_names, vec!["rule_fetch_applicable", "tracker_read"]);
        let characters_names: Vec<&str> =
            characters::fetch_tools().iter().map(|t| t.name).collect();
        assert_eq!(characters_names, vec!["char_query"]);
        let edges_names: Vec<&str> = edges::fetch_tools().iter().map(|t| t.name).collect();
        assert_eq!(edges_names, vec!["edge_query"]);
        let orgs_names: Vec<&str> = orgs::fetch_tools().iter().map(|t| t.name).collect();
        assert_eq!(orgs_names, vec!["org_query"]);
        let items_names: Vec<&str> = items::fetch_tools().iter().map(|t| t.name).collect();
        assert_eq!(items_names, vec!["inventory_query"]);
        let narrative_names: Vec<&str> = narrative::fetch_tools().iter().map(|t| t.name).collect();
        assert_eq!(
            narrative_names,
            vec!["arc_query", "thread_query", "belief_query", "rep_query"]
        );
    }
}
