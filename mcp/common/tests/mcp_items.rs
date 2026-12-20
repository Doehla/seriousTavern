//! T10 integration suite (§4.4, §8.3 "Items"): the items MCP query
//! path — `inventory_query` catalog mode (get-by-id) and owned mode
//! (owner/scope anchors) — plus dispatch/catalog hygiene. Expected
//! values come from the seeded fixture data, and every error path is a
//! NAMED error.
//!
//! 0014-T2 port: self-contained raw-SQL seeding via the shared support
//! module — the stored shapes are byte-identical to the server DAL
//! writes, and the query surface under test is `mcp_common` throughout.

use serde_json::json;

use mcp_common::{McpError, items};

mod support;
use support::{TempStore, scope_fixture, seed_catalog_item_full, seed_character, seed_owned_item};

// --- fixtures ------------------------------------------------------------------

/// Seed one campaign character (owner fixture — owners gate to live
/// char/org rows at write).
fn seed_char(conn: &doltlite::Connection, raw: &str, label: &str) {
    seed_character(
        conn,
        raw,
        label,
        "npc",
        "campaign",
        &json!({ "basics": { "name": label } }),
        &json!({}),
    )
    .expect("seed character");
}

/// Seed one live catalog entry + two owned items for `owner` (one
/// scope-anchored, one not — the scope filter must discriminate).
fn seed_inventory(conn: &doltlite::Connection, owner: &str) {
    seed_catalog_item_full(
        conn,
        "item.catalog.ration",
        "Ration",
        "A day's food.",
        "consumables",
        None,
        &json!({ "weight": 0.5 }),
        "campaign",
    )
    .expect("seed catalog item");
    seed_owned_item(
        conn,
        "item.owned.ration",
        "item.catalog.ration",
        3,
        owner,
        Some("scope.region.theland"),
    )
    .expect("seed owned ration");
    seed_owned_item(
        conn,
        "item.owned.lamp",
        "item.catalog.ration",
        1,
        owner,
        None,
    )
    .expect("seed owned lamp");
}

// --- 1. catalog mode ----------------------------------------------------------------------------

#[test]
fn inventory_query_catalog_mode() {
    let tmp = TempStore::new("catalog");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_catalog_item_full(
        &rw,
        "item.catalog.ration",
        "Ration",
        "A day's food.",
        "consumables",
        None,
        &json!({ "weight": 0.5 }),
        "baseline",
    )
    .expect("seed catalog item");

    let out = items::query(
        "inventory_query",
        &ro,
        &json!({ "catalog_id": "item.catalog.ration" }),
    )
    .expect("get");
    assert_eq!(out["catalog_id"], json!("item.catalog.ration"));
    assert_eq!(out["name"], json!("Ration"));
    assert_eq!(out["description"], json!("A day's food."));
    assert_eq!(out["category"], json!("consumables"));
    assert!(out["resclass_ref"].is_null());
    assert_eq!(out["properties"], json!({ "weight": 0.5 }));
    assert_eq!(out["provenance"], json!("baseline"));

    // Not-found is a NAMED Query error (schedule_inspect precedent).
    let err = items::query(
        "inventory_query",
        &ro,
        &json!({ "catalog_id": "item.catalog.absent" }),
    )
    .expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { tool, message }
            if *tool == "inventory_query" && message.contains("item.catalog.absent not found")),
        "expected named not-found error, got {err:?}"
    );
}

// --- 2. owned mode ---------------------------------------------------------------------------------

#[test]
fn inventory_query_owned_by_owner_and_scope() {
    let tmp = TempStore::new("owned");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    scope_fixture(&rw).expect("scope fixture");
    seed_char(&rw, "char.npc.alice", "Alice");
    seed_inventory(&rw, "char.npc.alice");

    // By owner: both of alice's items, ordered by id.
    let out = items::query(
        "inventory_query",
        &ro,
        &json!({ "owner_id": "char.npc.alice" }),
    )
    .expect("list");
    let records = out.as_array().expect("array");
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["owned_id"], json!("item.owned.lamp"));
    assert_eq!(records[1]["owned_id"], json!("item.owned.ration"));
    // Full §4.4 field set.
    assert_eq!(records[1]["catalog_ref"], json!("item.catalog.ration"));
    assert_eq!(records[1]["qty"], json!(3));
    assert_eq!(records[1]["owner_id"], json!("char.npc.alice"));
    assert_eq!(records[1]["scope_ref"], json!("scope.region.theland"));
    assert!(records[0]["scope_ref"].is_null());

    // By scope: only the scope-anchored item.
    let out = items::query(
        "inventory_query",
        &ro,
        &json!({ "scope_ref": "scope.region.theland" }),
    )
    .expect("list");
    let records = out.as_array().expect("array");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["owned_id"], json!("item.owned.ration"));

    // Another owner/scope: empty, not an error.
    let out = items::query(
        "inventory_query",
        &ro,
        &json!({ "owner_id": "char.npc.nobody" }),
    )
    .expect("list");
    assert_eq!(out, json!([]));
}

// --- 3. mode discrimination + bad args ----------------------------------------------------------------

#[test]
fn inventory_query_owned_mode_requires_exactly_one_anchor() {
    let tmp = TempStore::new("mode");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    // Zero anchors.
    let err = items::query("inventory_query", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, message }
            if *tool == "inventory_query" && message.contains("exactly one")),
        "expected named InvalidArgs, got {err:?}"
    );
    // Both anchors.
    let err = items::query(
        "inventory_query",
        &ro,
        &json!({ "owner_id": "char.npc.alice", "scope_ref": "scope.region.theland" }),
    )
    .expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, message }
            if *tool == "inventory_query" && message.contains("exactly one")),
        "expected named InvalidArgs, got {err:?}"
    );
}

#[test]
fn inventory_query_bad_args_are_named() {
    let tmp = TempStore::new("bad-args");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let invalid = |args: serde_json::Value| {
        let err = items::query("inventory_query", &ro, &args).expect_err("must error");
        assert!(
            matches!(&err, McpError::InvalidArgs { tool, .. } if *tool == "inventory_query"),
            "expected named InvalidArgs, got {err:?}"
        );
    };
    invalid(json!({ "catalog_id": 42 }));
    invalid(json!({ "catalog_id": "not-an-id" }));
    invalid(json!({ "owner_id": 42 }));
    invalid(json!({ "scope_ref": true }));
    // Malformed owner id: the DAL parses at the boundary — named Query.
    let err = items::query("inventory_query", &ro, &json!({ "owner_id": "not-an-id" }))
        .expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { tool, .. } if *tool == "inventory_query"),
        "expected named Query, got {err:?}"
    );
}

// --- 4. dispatch hygiene -------------------------------------------------------------------------------

#[test]
fn unknown_tool_is_a_named_error() {
    let tmp = TempStore::new("unknown");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let err = items::query("not_a_tool", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::UnknownTool { name } if name == "not_a_tool"),
        "expected UnknownTool, got {err:?}"
    );
}

/// The catalog stays metadata: the §8.3 name is listed, and dispatching
/// it never yields UnknownTool (T11 catalog-hygiene pattern). DEVIATION
/// from the mcp_rules suite: `inventory_query` with empty args yields a
/// NAMED InvalidArgs (owned mode requires exactly one anchor), so the
/// dispatch proof here is the named error itself.
#[test]
fn catalog_matches_dispatch_surface() {
    let tmp = TempStore::new("catalog-hygiene");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let names: Vec<&str> = items::fetch_tools().iter().map(|t| t.name).collect();
    assert_eq!(names, vec!["inventory_query"]);
    for name in names {
        let err = items::query(name, &ro, &json!({})).expect_err("empty args must not succeed");
        assert!(
            !matches!(err, McpError::UnknownTool { .. }),
            "catalog name {name} must dispatch (got UnknownTool)"
        );
    }
}
