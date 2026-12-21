//! T10 integration suite (§4.3, §8.3 "Orgs"): the orgs MCP query path —
//! `org_query` list mode and get-by-id over the orgs table — plus
//! dispatch/catalog hygiene. Expected values come from the seeded
//! fixture data, and every error path is a NAMED error.
//!
//! 0014-T2 port: self-contained raw-SQL seeding via the shared support
//! module — the stored shapes are byte-identical to the server DAL
//! writes, and the query surface under test is `mcp_common` throughout.

use serde_json::json;

use mcp_common::{McpError, orgs};

mod support;
use support::{TempStore, scope_fixture, seed_catalog_item_full, seed_character, seed_org};

// --- fixtures ------------------------------------------------------------------

/// Seed one campaign character (membership/structure refs gate to live
/// characters at write — orgs-suite `seed_char` precedent).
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

/// The default cohesion-input blob (§4.3/D3): every list empty, shaped
/// exactly like the server DAL's serde serialization of
/// `CohesionInputs::default()`.
fn default_cohesion_inputs() -> serde_json::Value {
    json!({
        "stock": [],
        "conflicts": [],
        "pressure": { "events": [], "scopes": [] },
        "rep": [],
    })
}

// --- 1. list mode -------------------------------------------------------------------------

#[test]
fn org_query_empty_store_returns_empty_list() {
    let tmp = TempStore::new("empty");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let out = orgs::query("org_query", &ro, &json!({})).expect("list");
    assert_eq!(out, json!([]));
}

#[test]
fn org_query_lists_with_membership_and_cohesion() {
    let tmp = TempStore::new("list");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    scope_fixture(&rw).expect("scope fixture");
    seed_char(&rw, "char.npc.a", "A");
    seed_char(&rw, "char.npc.b", "B");
    // Cohesion stock refs gate to live `item_catalog` rows at write.
    seed_catalog_item_full(
        &rw,
        "item.catalog.ingot",
        "Iron ingot",
        "Standard worked iron.",
        "materials",
        None,
        &json!({}),
        "campaign",
    )
    .expect("seed catalog item");

    // Membership seeded OUT of alphabetical order: the surface must
    // return the stored order verbatim (no re-sorting).
    seed_org(
        &rw,
        "org.guild.smiths",
        "guild",
        "Smiths",
        "Works iron for the garrison.",
        "campaign",
        None,
        Some("scope.region.theland"),
        "player",
        &json!({ "leadership": ["char.npc.a"], "offices": {} }),
        &json!(["char.npc.b", "char.npc.a"]),
        &json!({
            "stock": [{ "ref": "item.catalog.ingot", "qty": 2 }],
            "conflicts": [],
            "pressure": { "events": [], "scopes": [] },
            "rep": [],
        }),
        "steady",
    )
    .expect("create org");

    let out = orgs::query("org_query", &ro, &json!({})).expect("list");
    let records = out.as_array().expect("array");
    assert_eq!(records.len(), 1);
    let org = &records[0];
    assert_eq!(org["id"], json!("org.guild.smiths"));
    assert_eq!(org["kind"], json!("guild"));
    assert_eq!(org["label"], json!("Smiths"));
    assert_eq!(org["provenance"], json!("campaign"));
    assert_eq!(org["scope_ref"], json!("scope.region.theland"));
    assert_eq!(org["visibility"], json!("player"));
    assert_eq!(org["cohesion_level"], json!("steady"));
    // Membership: stored order, verbatim.
    assert_eq!(org["membership"], json!(["char.npc.b", "char.npc.a"]));
    // Structure blob.
    assert_eq!(org["structure"]["leadership"], json!(["char.npc.a"]));
    assert_eq!(org["structure"]["offices"], json!({}));
    // Cohesion-input blob (stock entry: `ref` key + qty).
    assert_eq!(
        org["cohesion_inputs"]["stock"],
        json!([{ "ref": "item.catalog.ingot", "qty": 2 }])
    );
    assert_eq!(org["cohesion_inputs"]["conflicts"], json!([]));
}

// --- 2. get-by-id --------------------------------------------------------------------------------

#[test]
fn org_query_get_by_id_and_not_found() {
    let tmp = TempStore::new("get");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_org(
        &rw,
        "org.guild.smiths",
        "guild",
        "Smiths",
        "Works iron.",
        "baseline",
        None,
        None,
        "gm",
        &json!({ "leadership": [], "offices": {} }),
        &json!([]),
        &default_cohesion_inputs(),
        "steady",
    )
    .expect("create org");

    let out = orgs::query("org_query", &ro, &json!({ "org_id": "org.guild.smiths" })).expect("get");
    assert_eq!(out["id"], json!("org.guild.smiths"));
    assert_eq!(out["visibility"], json!("gm"));

    // Not-found is a NAMED Query error (schedule_inspect precedent).
    let err = orgs::query("org_query", &ro, &json!({ "org_id": "org.guild.absent" }))
        .expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { tool, message }
            if *tool == "org_query" && message.contains("org.guild.absent not found")),
        "expected named not-found error, got {err:?}"
    );
}

// --- 3. bad args -----------------------------------------------------------------------------------

#[test]
fn org_query_bad_args_are_named() {
    let tmp = TempStore::new("bad-args");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    // Wrong-typed org_id must not silently fall through to the list.
    let err = orgs::query("org_query", &ro, &json!({ "org_id": 42 })).expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, .. } if *tool == "org_query"),
        "expected named InvalidArgs, got {err:?}"
    );
    let err =
        orgs::query("org_query", &ro, &json!({ "org_id": "not-an-id" })).expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, .. } if *tool == "org_query"),
        "expected named InvalidArgs, got {err:?}"
    );
}

// --- 4. org_query: name-fragment search (0015-T2) ----------------------------------------------------

/// `name_fragment` narrows the list by case-insensitive label substring
/// (0015-T2 §6.4): case-insensitive matching, empty array on no match,
/// and the param is IGNORED in get-by-id mode (never parsed).
#[test]
fn org_query_name_fragment_search() {
    let tmp = TempStore::new("org-search");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let seed = |id: &str, kind: &str, label: &str| {
        seed_org(
            &rw,
            id,
            kind,
            label,
            "Fixture org.",
            "campaign",
            None,
            None,
            "player",
            &json!({ "leadership": [], "offices": {} }),
            &json!([]),
            &default_cohesion_inputs(),
            "stable",
        )
        .expect("seed org");
    };
    seed("org.guild.smiths", "guild", "Smiths");
    seed("org.cult.ash", "cult", "Ash Covenant");
    seed("org.guild.weavers", "guild", "Weavers");

    let search = |frag: &str| {
        orgs::query("org_query", &ro, &json!({ "name_fragment": frag })).expect("search")
    };
    let ids = |out: &serde_json::Value| -> Vec<String> {
        out.as_array()
            .expect("array")
            .iter()
            .map(|r| r["id"].as_str().expect("id").to_string())
            .collect()
    };

    // Case-insensitive substring match.
    assert_eq!(ids(&search("smith")), vec!["org.guild.smiths"]);
    assert_eq!(
        ids(&search("SMITH")),
        vec!["org.guild.smiths"],
        "case-insensitive"
    );
    assert_eq!(ids(&search("weaver")), vec!["org.guild.weavers"]);

    // No match → empty array (never an error).
    assert_eq!(search("zzz"), json!([]));

    // Get-by-id mode: the fragment is IGNORED (the id branch returns
    // first — name_fragment is never parsed, §3).
    let out = orgs::query(
        "org_query",
        &ro,
        &json!({ "org_id": "org.cult.ash", "name_fragment": "zzz" }),
    )
    .expect("get");
    assert_eq!(out["id"], json!("org.cult.ash"));
    assert_eq!(out["label"], json!("Ash Covenant"));
}

// --- 5. dispatch hygiene ------------------------------------------------------------------------------

#[test]
fn unknown_tool_is_a_named_error() {
    let tmp = TempStore::new("unknown");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let err = orgs::query("not_a_tool", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::UnknownTool { name } if name == "not_a_tool"),
        "expected UnknownTool, got {err:?}"
    );
}

/// The catalog stays metadata: the §8.3 name is listed, and dispatching
/// it never yields UnknownTool (T11 catalog-hygiene pattern; adaptive —
/// `org_query` with empty args legitimately succeeds as an empty list
/// on an empty store, so Ok OR a named error both prove dispatch).
#[test]
fn catalog_matches_dispatch_surface() {
    let tmp = TempStore::new("catalog");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let names: Vec<&str> = orgs::fetch_tools().iter().map(|t| t.name).collect();
    assert_eq!(names, vec!["org_query"]);
    for name in names {
        match orgs::query(name, &ro, &json!({})) {
            Ok(_) => {}
            Err(err) => assert!(
                !matches!(err, McpError::UnknownTool { .. }),
                "catalog name {name} must dispatch (got UnknownTool)"
            ),
        }
    }
}
