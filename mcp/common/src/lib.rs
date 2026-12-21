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
//! Seam only: no protocol transport in this crate — rmcp is a workspace
//! dep of the per-domain server crates, which own the stdio transport.
//! Per game_system.md §8.2 this module only ever hosts the READ/QUERY
//! class — pure reads, no side effects.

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
#[derive(Debug, Clone, PartialEq)] // Eq dropped: serde_json::Value is not Eq
pub struct FetchTool {
    /// snake_case tool name (e.g. `lore_query`).
    pub name: &'static str,
    /// One-line purpose, mirroring the §8.3 catalog entry (kept:
    /// existing catalog tests pin it; description starts with it).
    pub summary: &'static str,
    /// Full model-facing description = summary + §1.2 contract notes
    /// (format + discovery). Single source for every bin's tools/list.
    pub description: &'static str,
    /// Full JSON-Schema object for the tool's args. Advisory: rmcp
    /// never enforces (get_tool unoverridden); runtime validation in
    /// the query impls stays authoritative.
    pub input_schema: serde_json::Value,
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

    /// The 18 (tool, field) pairs whose params are §1.2 entity ids
    /// (0015-T1 design §1/§4.3). Everything else in the 15-tool surface
    /// is runtime-raw or non-string and must NOT carry a pattern.
    const ID_FIELDS: &[(&str, &str)] = &[
        ("tracker_read", "character_id"),
        ("tracker_read", "tracker_id"),
        ("char_query", "char_id"),
        ("event_schedule_inspect", "event_id"),
        ("edge_query", "root"),
        ("edge_query", "from"),
        ("edge_query", "to"),
        ("org_query", "org_id"),
        ("inventory_query", "catalog_id"),
        ("inventory_query", "owner_id"),
        ("inventory_query", "scope_ref"),
        ("arc_query", "id"),
        ("thread_query", "id"),
        ("belief_query", "id"),
        ("belief_query", "holder"),
        ("rep_query", "id"),
        ("rep_query", "holder"),
        ("rep_query", "faction"),
    ];

    /// Every §1.2 id field's schema carries the shared-crate pattern
    /// constant — and NOTHING else does (exhaustiveness in BOTH
    /// directions: missing patterns AND accidental pattern-adds on
    /// non-id params like calendar `scope`/`rtype` or edge `kind`).
    /// Referencing `serious_tavern_shared::ids::ENTITY_ID_PATTERN`
    /// (not the mcp shim) pins schema <-> constant equality; T0 pinned
    /// the constants against the validators, so transitively the schema
    /// grammar == `EntityId::parse`.
    #[test]
    fn every_id_field_schema_carries_the_entity_id_pattern() {
        let tools = fetch_tools();
        for (tool_name, field) in ID_FIELDS {
            let tool = tools
                .iter()
                .find(|t| t.name == *tool_name)
                .unwrap_or_else(|| panic!("catalog missing tool {tool_name}"));
            assert_eq!(
                &tool.input_schema["properties"][field]["pattern"],
                &serde_json::json!(serious_tavern_shared::ids::ENTITY_ID_PATTERN),
                "{tool_name}.{field} must carry the §1.2 id pattern"
            );
        }
        for tool in &tools {
            let properties = tool.input_schema["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{}: properties must be a JSON object", tool.name));
            for (field, spec) in properties {
                let has_pattern = spec.get("pattern").is_some();
                let in_table = ID_FIELDS.contains(&(tool.name, field.as_str()));
                assert_eq!(
                    has_pattern, in_table,
                    "{}.{field}: pattern presence must match the id-fields table",
                    tool.name
                );
            }
        }
    }

    /// §8.2 enforceability guard (0015-T3 §5.1): the steer recovery
    /// table is exhaustive in BOTH directions against ID_FIELDS (a new
    /// id field forces a recovery entry in the same commit), every
    /// recovery string is pinned verbatim against design §2.3 (a wording
    /// change must be deliberate and land here in the same commit),
    /// recoveries keep the imperative "discover …" shape, and the
    /// template separator is byte-pinned (EM DASH U+2014) so §2.2 can't
    /// drift. Known limitation: a future 19th id field fails check 1
    /// here AND must extend the mcp_steer.rs sweep pair tables.
    #[test]
    fn steer_recovery_table_is_pinned() {
        use crate::shared::steer;

        // 1. Exhaustiveness in BOTH directions vs ID_FIELDS (sorted-pair
        //    comparison — same pattern as the pattern-IFF pin): every id
        //    field has a recovery entry (no missing) and no non-id field
        //    has one (no extra).
        let mut id_fields: Vec<(&str, &str)> = ID_FIELDS.to_vec();
        let mut recovered: Vec<(&str, &str)> = steer::RECOVERED_PAIRS.to_vec();
        id_fields.sort_unstable();
        recovered.sort_unstable();
        assert_eq!(
            recovered, id_fields,
            "steer::RECOVERED_PAIRS must equal ID_FIELDS in both directions"
        );

        // 2. Exact wording pin — the §2.3 table written out; a wording
        //    change must be deliberate and land here in the same commit.
        let expected: &[(&str, &str, &str)] = &[
            (
                "char_query",
                "char_id",
                "discover valid ids with char_query (omit 'char_id' to list, or search by name_fragment)",
            ),
            (
                "org_query",
                "org_id",
                "discover valid ids with org_query (omit 'org_id' to list, or search by name_fragment)",
            ),
            (
                "arc_query",
                "id",
                "discover valid ids with arc_query (omit 'id' for list mode, or search by name_fragment)",
            ),
            (
                "thread_query",
                "id",
                "discover valid ids with thread_query (omit 'id' for list mode, or search by name_fragment)",
            ),
            (
                "belief_query",
                "id",
                "discover valid ids with belief_query (omit id for list mode)",
            ),
            (
                "belief_query",
                "holder",
                "discover valid ids with belief_query (omit id for list mode)",
            ),
            (
                "rep_query",
                "id",
                "discover related reps with rep_query by 'holder' or 'faction' (no bare list view)",
            ),
            (
                "rep_query",
                "holder",
                "discover related reps with rep_query by 'holder' or 'faction' (no bare list view)",
            ),
            (
                "rep_query",
                "faction",
                "discover related reps with rep_query by 'holder' or 'faction' (no bare list view)",
            ),
            (
                "inventory_query",
                "catalog_id",
                "discover catalog ids with inventory_query (search by name_fragment)",
            ),
            (
                "inventory_query",
                "owner_id",
                "discover owner/scope ids with char_query/org_query (omit 'char_id'/'org_id' to list)",
            ),
            (
                "inventory_query",
                "scope_ref",
                "discover owner/scope ids with char_query/org_query (omit 'char_id'/'org_id' to list)",
            ),
            (
                "event_schedule_inspect",
                "event_id",
                "discover event ids by inspecting a full day range (from_day/to_day) instead",
            ),
            (
                "edge_query",
                "root",
                "discover endpoint ids with edge_query (no 'root': list/filter mode)",
            ),
            (
                "edge_query",
                "from",
                "discover endpoint ids with edge_query (no 'root': list/filter mode)",
            ),
            (
                "edge_query",
                "to",
                "discover endpoint ids with edge_query (no 'root': list/filter mode)",
            ),
            (
                "tracker_read",
                "character_id",
                "discover character ids with char_query (omit 'char_id' to list)",
            ),
            (
                "tracker_read",
                "tracker_id",
                "discover live tracker ids with rule_fetch_applicable",
            ),
        ];
        for (tool, field, want) in expected {
            assert_eq!(
                steer::recovery_for(tool, field),
                *want,
                "{tool}.{field}: recovery wording drifted from the §2.3 pin"
            );
        }
        // The expected table covers exactly the recovered pair set (no
        // pair silently unchecked).
        let mut expected_pairs: Vec<(&str, &str)> =
            expected.iter().map(|(t, f, _)| (*t, *f)).collect();
        expected_pairs.sort_unstable();
        assert_eq!(expected_pairs, recovered);

        // 3. Style pin: every recovery is an imperative discovery action.
        for (tool, field) in steer::RECOVERED_PAIRS {
            assert!(
                steer::recovery_for(tool, field).starts_with("discover "),
                "{tool}.{field}: recovery must start with 'discover '"
            );
        }

        // 4. Template pin: separator byte-for-byte (EM DASH U+2014).
        assert_eq!(steer::steered("core", "rec"), "core — rec");
        assert_eq!(steer::STEER_SEPARATOR, " — ");
    }

    /// Drift guard + contract pins (§3.1): every id-bearing tool's
    /// description starts with its summary, states the §1.2 id format,
    /// and states the tool's real discovery path; the 4 non-id tools
    /// keep description == summary verbatim (scope discipline).
    /// lore_query is covered by its own pin below.
    #[test]
    fn descriptions_state_format_and_discovery() {
        let tools = fetch_tools();
        // (tool, pinned discovery substring from the §3.2 literals)
        let expectations: &[(&str, &str)] = &[
            ("event_schedule_inspect", "the way to discover event ids"),
            ("tracker_read", "rule_fetch_applicable"),
            ("char_query", "omit it to list"),
            ("edge_query", "no root: list/filter mode"),
            ("org_query", "omit it to list"),
            ("inventory_query", "exactly one of owner_id or scope_ref"),
            ("arc_query", "omit it for list mode"),
            ("thread_query", "omit it for list mode"),
            ("belief_query", "omit id for list mode"),
            (
                "rep_query",
                "one of 'id', 'holder', or 'faction' is required",
            ),
        ];
        for (tool_name, discovery) in expectations {
            let tool = tools
                .iter()
                .find(|t| t.name == *tool_name)
                .unwrap_or_else(|| panic!("catalog missing tool {tool_name}"));
            assert!(
                tool.description.starts_with(tool.summary),
                "{tool_name}: description must start with the summary"
            );
            assert!(
                tool.description.contains("§1.2 id"),
                "{tool_name}: description must state the §1.2 id format"
            );
            assert!(
                tool.description.contains(discovery),
                "{tool_name}: description must state the discovery path ({discovery})"
            );
        }
        for tool_name in [
            "calendar_read_date",
            "event_list_for_day",
            "event_history_query",
            "rule_fetch_applicable",
        ] {
            let tool = tools
                .iter()
                .find(|t| t.name == tool_name)
                .unwrap_or_else(|| panic!("catalog missing tool {tool_name}"));
            assert_eq!(
                tool.description, tool.summary,
                "{tool_name}: non-id tools keep description == summary"
            );
        }
    }

    /// lore_query's honest availability note (§6.2): pins the note
    /// against LORE_QUERY_NOT_IMPLEMENTED drift at the surface level
    /// (the mcp-lore bin quotes the same error text).
    #[test]
    fn lore_query_description_states_the_deferral() {
        let tool = fetch_tools()
            .into_iter()
            .find(|t| t.name == "lore_query")
            .expect("catalog missing lore_query");
        assert!(tool.description.contains("NOT YET IMPLEMENTED"));
        assert!(
            tool.description.contains(
                "MCP query lore_query failed: not implemented until the §1.6 \
                 visibility/audience wiring lands (name-only catalog entry)"
            ),
            "lore_query: description must quote the guaranteed error text"
        );
    }

    /// Data-level twin of the e2e wire assertion: every input_schema
    /// is a JSON object of type "object".
    #[test]
    fn every_input_schema_is_an_object() {
        for tool in fetch_tools() {
            assert!(
                tool.input_schema.is_object(),
                "{}: input_schema must be a JSON object",
                tool.name
            );
            assert_eq!(
                tool.input_schema["type"],
                serde_json::json!("object"),
                "{}: input_schema type must be \"object\"",
                tool.name
            );
        }
    }

    /// 0015-T2: name-fragment search is pinned — exactly the 5 search-capable
    /// tools carry `name_fragment` as a plain string param (no pattern: not
    /// an id field), and each description states the search path.
    #[test]
    fn search_params_are_pinned() {
        let tools = fetch_tools();
        let expectations: &[(&str, &str)] = &[
            (
                "char_query",
                "name_fragment narrows the list by case-insensitive label substring",
            ),
            (
                "org_query",
                "name_fragment narrows the list by case-insensitive label substring",
            ),
            (
                "inventory_query",
                "name_fragment searches catalog entries by case-insensitive name substring",
            ),
            (
                "arc_query",
                "name_fragment narrows the list by case-insensitive substring of the id slug",
            ),
            (
                "thread_query",
                "name_fragment narrows the list by case-insensitive substring of the id slug",
            ),
        ];
        for (tool_name, phrase) in expectations {
            let tool = tools
                .iter()
                .find(|t| t.name == *tool_name)
                .unwrap_or_else(|| panic!("catalog missing tool {tool_name}"));
            assert_eq!(
                tool.input_schema["properties"]["name_fragment"],
                serde_json::json!({ "type": "string" }),
                "{tool_name}: name_fragment must be a plain string param (no pattern)"
            );
            assert!(
                tool.description.contains(phrase),
                "{tool_name}: description must state the search path ({phrase})"
            );
        }
        for tool in &tools {
            if !expectations.iter().any(|(n, _)| n == &tool.name) {
                assert!(
                    tool.input_schema["properties"]
                        .get("name_fragment")
                        .is_none(),
                    "{}: only search-capable tools carry name_fragment",
                    tool.name
                );
            }
        }
    }
}
