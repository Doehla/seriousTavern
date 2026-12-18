//! T10 integration suite (§4.2/§6.3, §8.3 "Edges"): the edges MCP query
//! path — `edge_query` list/filter mode over the edge table and
//! derived-view mode (recursive CTE traversal) — plus dispatch/catalog
//! hygiene. Expected values come from the seeded fixture data, and
//! every error path is a NAMED error.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use mcp_common::{McpError, edges};
use serious_tavern::characters::{Provenance as CharProvenance, create_character};
use serious_tavern::edges::create_edge;
use serious_tavern::ids::EntityId;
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
            "st-mcp-edges-{}-{}-{}.doltlite",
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
    EntityId::parse(raw).expect("valid edges-suite id")
}

/// Seed one campaign character (edge endpoint fixture — endpoints gate
/// to live rows at write).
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

/// Seed one undirected edge through the gated surface (orgs-suite
/// `seed_edge` precedent).
fn seed_edge(store: &Store, edge: &str, from: &EntityId, to: &EntityId, kind: &str) {
    create_edge(
        store,
        &id(edge),
        &format!("label-{edge}"),
        from,
        to,
        false,
        kind,
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("seed edge");
}

// --- 1. list/filter mode -------------------------------------------------------------------

#[test]
fn edge_query_empty_store_returns_empty_list() {
    let tmp = TempStore::new("empty");
    let _store = tmp.create();
    let ro = tmp.open_ro();
    let out = edges::query("edge_query", &ro, &json!({})).expect("list");
    assert_eq!(out, json!([]));
}

#[test]
fn edge_query_lists_and_filters() {
    let tmp = TempStore::new("list");
    let store = tmp.create();
    let ro = tmp.open_ro();
    let a = seed_char(&store, "char.npc.a", "A");
    let b = seed_char(&store, "char.npc.b", "B");
    let c = seed_char(&store, "char.npc.c", "C");
    seed_edge(&store, "rel.edge.a-b", &a, &b, "parent");
    seed_edge(&store, "rel.edge.b-c", &b, &c, "sibling");
    seed_edge(&store, "rel.edge.c-a", &c, &a, "ally");

    // No filters: all edges, ordered by id.
    let out = edges::query("edge_query", &ro, &json!({})).expect("list");
    let records = out.as_array().expect("array");
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["id"], json!("rel.edge.a-b"));
    assert_eq!(records[1]["id"], json!("rel.edge.b-c"));
    assert_eq!(records[2]["id"], json!("rel.edge.c-a"));
    // Full §4.2 field set on each record.
    assert_eq!(records[0]["from_id"], json!("char.npc.a"));
    assert_eq!(records[0]["to_id"], json!("char.npc.b"));
    assert_eq!(records[0]["kind"], json!("parent"));
    assert_eq!(records[0]["directed"], json!(false));
    assert_eq!(records[0]["visibility"], json!("player"));

    // Kind filter.
    let out = edges::query("edge_query", &ro, &json!({ "kind": "parent" })).expect("list");
    let records = out.as_array().expect("array");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["id"], json!("rel.edge.a-b"));

    // Single endpoint: direction-agnostic "touching" semantics.
    let out = edges::query("edge_query", &ro, &json!({ "from": "char.npc.b" })).expect("list");
    let touching_b = out.as_array().expect("array");
    assert_eq!(touching_b.len(), 2);
    let out = edges::query("edge_query", &ro, &json!({ "to": "char.npc.b" })).expect("list");
    assert_eq!(out.as_array().unwrap().len(), 2);

    // Both endpoints: STRICT from→to (not merely touching both).
    let out = edges::query(
        "edge_query",
        &ro,
        &json!({ "from": "char.npc.a", "to": "char.npc.b" }),
    )
    .expect("list");
    let records = out.as_array().expect("array");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["id"], json!("rel.edge.a-b"));
    // The reverse pair does not exist as a from→to edge.
    let out = edges::query(
        "edge_query",
        &ro,
        &json!({ "from": "char.npc.b", "to": "char.npc.a" }),
    )
    .expect("list");
    assert_eq!(out.as_array().unwrap().len(), 0);
}

// --- 2. derived-view mode -------------------------------------------------------------------

#[test]
fn edge_query_derived_view_traverses_depth_ordered() {
    let tmp = TempStore::new("derived");
    let store = tmp.create();
    let ro = tmp.open_ro();
    let a = seed_char(&store, "char.npc.a", "A");
    let b = seed_char(&store, "char.npc.b", "B");
    let c = seed_char(&store, "char.npc.c", "C");
    seed_edge(&store, "rel.edge.a-b", &a, &b, "parent");
    seed_edge(&store, "rel.edge.b-c", &b, &c, "sibling");

    // Full walk from `a`: edges-only output (the depth-0 root seed is
    // excluded by the DAL), depth-ordered.
    let out = edges::query("edge_query", &ro, &json!({ "root": "char.npc.a" })).expect("walk");
    let rows = out.as_array().expect("array");
    assert_eq!(rows.len(), 2, "expected 2 edge rows, got {rows:?}");
    // Depth-ordered (walk invariant).
    for pair in rows.windows(2) {
        let (d0, d1) = (
            pair[0]["depth"].as_i64().expect("numeric depth"),
            pair[1]["depth"].as_i64().expect("numeric depth"),
        );
        assert!(d0 <= d1, "rows not depth-ordered");
    }
    let edge_rows: Vec<&Value> = rows.iter().filter(|r| r["edge_id"] != json!("")).collect();
    assert_eq!(edge_rows.len(), 2);
    assert_eq!(edge_rows[0]["edge_id"], json!("rel.edge.a-b"));
    assert_eq!(edge_rows[0]["depth"], json!(1));
    assert_eq!(edge_rows[1]["edge_id"], json!("rel.edge.b-c"));
    assert_eq!(edge_rows[1]["depth"], json!(2));

    // max_depth caps the walk.
    let out = edges::query(
        "edge_query",
        &ro,
        &json!({ "root": "char.npc.a", "max_depth": 1 }),
    )
    .expect("walk");
    let rows = out.as_array().expect("array");
    assert!(
        rows.iter()
            .all(|r| r["depth"].as_i64().expect("numeric depth") <= 1)
    );
    assert!(
        rows.iter().any(|r| r["edge_id"] == json!("rel.edge.a-b")),
        "depth-1 edge must be present"
    );
    assert!(
        rows.iter().all(|r| r["edge_id"] != json!("rel.edge.b-c")),
        "depth-2 edge must be cut off"
    );

    // Kinds whitelist: from `b`, only the sibling edge survives.
    let out = edges::query(
        "edge_query",
        &ro,
        &json!({ "root": "char.npc.b", "kinds": ["sibling"] }),
    )
    .expect("walk");
    let rows = out.as_array().expect("array");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["edge_id"], json!("rel.edge.b-c"));

    // Empty whitelist: deterministic empty result (DAL short-circuit).
    let out = edges::query(
        "edge_query",
        &ro,
        &json!({ "root": "char.npc.a", "kinds": [] }),
    )
    .expect("walk");
    assert_eq!(out, json!([]));
}

// --- 3. bad args --------------------------------------------------------------------------------

#[test]
fn edge_query_bad_args_are_named() {
    let tmp = TempStore::new("bad-args");
    let _store = tmp.create();
    let ro = tmp.open_ro();
    let invalid = |args: Value| {
        let err = edges::query("edge_query", &ro, &args).expect_err("must error");
        assert!(
            matches!(&err, McpError::InvalidArgs { tool, .. } if *tool == "edge_query"),
            "expected named InvalidArgs, got {err:?}"
        );
    };
    invalid(json!({ "root": 42 }));
    invalid(json!({ "root": "not-an-id" }));
    invalid(json!({ "root": "char.npc.a", "kinds": "parent" }));
    invalid(json!({ "root": "char.npc.a", "kinds": [42] }));
    invalid(json!({ "root": "char.npc.a", "max_depth": -1 }));
    invalid(json!({ "root": "char.npc.a", "max_depth": 1.5 }));
    invalid(json!({ "root": "char.npc.a", "max_depth": 99999999999_u64 }));
    // List-mode endpoint args are typed too.
    invalid(json!({ "from": 7 }));
    invalid(json!({ "kind": true }));
}

// --- 4. dispatch hygiene ----------------------------------------------------------------------------

#[test]
fn unknown_tool_is_a_named_error() {
    let tmp = TempStore::new("unknown");
    let _store = tmp.create();
    let ro = tmp.open_ro();
    let err = edges::query("not_a_tool", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::UnknownTool { name } if name == "not_a_tool"),
        "expected UnknownTool, got {err:?}"
    );
}

/// The catalog stays metadata: the §8.3 name is listed, and dispatching
/// it never yields UnknownTool (T11 catalog-hygiene pattern; adaptive —
/// `edge_query` with empty args legitimately succeeds as an empty list
/// on an empty store, so Ok OR a named error both prove dispatch).
#[test]
fn catalog_matches_dispatch_surface() {
    let tmp = TempStore::new("catalog");
    let _store = tmp.create();
    let ro = tmp.open_ro();
    let names: Vec<&str> = edges::fetch_tools().iter().map(|t| t.name).collect();
    assert_eq!(names, vec!["edge_query"]);
    for name in names {
        match edges::query(name, &ro, &json!({})) {
            Ok(_) => {}
            Err(err) => assert!(
                !matches!(err, McpError::UnknownTool { .. }),
                "catalog name {name} must dispatch (got UnknownTool)"
            ),
        }
    }
}
