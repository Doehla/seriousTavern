//! T10 integration suite (§4.3, §8.3 "Orgs"): the orgs MCP query path —
//! `org_query` get/list over org records with membership (stored order,
//! verbatim), structure, cohesion inputs/level, and scope anchor — plus
//! dispatch/catalog hygiene. Expected values come from the seeded
//! fixture data, and every error path is a NAMED error.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use mcp_common::{McpError, orgs};
use serious_tavern::characters::{Provenance as CharProvenance, create_character};
use serious_tavern::ids::EntityId;
use serious_tavern::orgs::{CohesionInputs, OrgStructure, Provenance as OrgProvenance, create_org};
use serious_tavern::store::Store;

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule).
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-mcp-orgs-{}-{}-{}.doltlite",
            std::process::id(),
            n,
            label
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn create(&self) -> Store {
        Store::create(self.path()).expect("Store::create")
    }

    /// Open a second connection to the same file in READ-ONLY mode —
    /// the surface the MCP query tools see (0011-T2: the query crate
    /// never holds write access).
    fn open_ro(&self) -> mcp_common::ReadOnlyStore {
        mcp_common::ReadOnlyStore::open(self.path()).expect("ReadOnlyStore::open")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// --- fixtures ------------------------------------------------------------------

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid orgs-suite id")
}

/// Seed one campaign character (membership/structure refs gate to live
/// characters at write — orgs-suite `seed_char` precedent).
fn seed_char(store: &Store, raw: &str, label: &str) -> EntityId {
    let cid = id(raw);
    create_character(
        store,
        &cid,
        "npc",
        CharProvenance::Campaign,
        None,
        label,
        &json!({ "basics": { "name": label } }),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
    cid
}

/// Scope fixture: one region kind + one instance (org `scope_ref` gates
/// to live scope instances at write).
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("scope kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("scope instance");
}

/// Seed one live catalog entry (cohesion stock refs gate to live
/// `item_catalog` rows at write).
fn seed_catalog_item(store: &Store, raw: &str) {
    serious_tavern::items::create_catalog_item(
        store,
        &id(raw),
        serious_tavern::items::Provenance::Campaign,
        "Iron ingot",
        "Standard worked iron.",
        "materials",
        None,
        &json!({}),
    )
    .expect("seed catalog item");
}

// --- 1. list mode -------------------------------------------------------------------------

#[test]
fn org_query_empty_store_returns_empty_list() {
    let tmp = TempStore::new("empty");
    let _store = tmp.create();
    let ro = tmp.open_ro();
    let out = orgs::query("org_query", &ro, &json!({})).expect("list");
    assert_eq!(out, json!([]));
}

#[test]
fn org_query_lists_with_membership_and_cohesion() {
    let tmp = TempStore::new("list");
    let store = tmp.create();
    let ro = tmp.open_ro();
    scope_fixture(&store);
    let a = seed_char(&store, "char.npc.a", "A");
    let b = seed_char(&store, "char.npc.b", "B");
    seed_catalog_item(&store, "item.catalog.ingot");

    // Membership seeded OUT of alphabetical order: the surface must
    // return the stored order verbatim (no re-sorting).
    let structure = OrgStructure {
        leadership: vec![a.clone()],
        offices: BTreeMap::new(),
    };
    let mut cohesion_inputs = CohesionInputs::default();
    cohesion_inputs.stock.push(serious_tavern::orgs::StockItem {
        item_ref: id("item.catalog.ingot"),
        qty: 2,
    });
    create_org(
        &store,
        &id("org.guild.smiths"),
        "guild",
        OrgProvenance::Campaign,
        None,
        "Smiths",
        "Works iron for the garrison.",
        Some(&id("scope.region.theland")),
        "player",
        &structure,
        &[b.clone(), a.clone()],
        &cohesion_inputs,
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    create_org(
        &store,
        &id("org.guild.smiths"),
        "guild",
        OrgProvenance::Baseline,
        None,
        "Smiths",
        "Works iron.",
        None,
        "gm",
        &OrgStructure {
            leadership: vec![],
            offices: BTreeMap::new(),
        },
        &[],
        &CohesionInputs::default(),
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
    let _store = tmp.create();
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

// --- 4. dispatch hygiene ------------------------------------------------------------------------------

#[test]
fn unknown_tool_is_a_named_error() {
    let tmp = TempStore::new("unknown");
    let _store = tmp.create();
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
    let _store = tmp.create();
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
