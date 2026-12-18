//! T12 integration suite (§3.2, §8.3 "Rules & checks"): the rules MCP
//! query path — `rule_fetch_applicable` over the manifest-selected
//! ruleset (module grouping, resolved refs, provenance pass-through),
//! `tracker_read`'s delegation to the characters MCP implementation
//! (T10 resolution of the 2026-12-12 deferral), and dispatch/catalog
//! hygiene. Expected values come from the seeded fixture data (the same
//! source the tool reads), and every error path is a NAMED error.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use mcp_common::McpError;
use mcp_common::rules::query;
use serious_tavern::campaign::set_manifest;
use serious_tavern::ids::EntityId;
use serious_tavern::rules::{Provenance, create_entry, create_module};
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
            "st-mcp-rules-{}-{}-{}.doltlite",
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
    EntityId::parse(raw).expect("valid rule id")
}

/// Seed the ruleset fixture: a baseline module (`rule.module.combat`)
/// with three entries (two checks — the second referencing the first —
/// and one campaign-provenance tracker), plus a second campaign module
/// (`rule.module.fieldwork`) that stays OUT of the selection.
/// Entries seed in dependency order: `create_entry` gates the module
/// ref AND every entry ref against live rule ids (§1.2 apply gate).
fn ruleset_fixture(store: &Store) {
    create_module(
        store,
        &id("rule.module.combat"),
        "Combat",
        &json!({ "version": 1 }),
        Provenance::Baseline,
    )
    .expect("create combat module");
    create_module(
        store,
        &id("rule.module.fieldwork"),
        "Fieldwork",
        &json!({}),
        Provenance::Campaign,
    )
    .expect("create fieldwork module");
    create_entry(
        store,
        &id("rule.check.attack-roll"),
        &id("rule.module.combat"),
        &json!({ "formula": "2d6" }),
        &[],
        Provenance::Baseline,
    )
    .expect("create attack-roll");
    create_entry(
        store,
        &id("rule.check.opposed-strength"),
        &id("rule.module.combat"),
        &json!({ "formula": "opposed" }),
        &[id("rule.check.attack-roll")],
        Provenance::Baseline,
    )
    .expect("create opposed-strength");
    create_entry(
        store,
        &id("rule.tracker.strength"),
        &id("rule.module.combat"),
        &json!({ "min": 1 }),
        &[],
        Provenance::Campaign,
    )
    .expect("create strength tracker");
    create_entry(
        store,
        &id("rule.procedure.stance-change"),
        &id("rule.module.combat"),
        &json!({ "step": "declare" }),
        &[],
        Provenance::Baseline,
    )
    .expect("create stance-change procedure");
    set_manifest(store, "selections.ruleset", "rule.module.combat").expect("select ruleset");
}

/// Find one entry JSON by id (order-independent assertion helper).
fn entry<'a>(entries: &'a [serde_json::Value], entry_id: &str) -> &'a serde_json::Value {
    entries
        .iter()
        .find(|e| e["entry_id"] == json!(entry_id))
        .unwrap_or_else(|| panic!("entry {entry_id} missing"))
}

// --- 1. happy path ----------------------------------------------------------------

#[test]
fn fetch_applicable_returns_selected_ruleset_grouped() {
    let tmp = TempStore::new("happy");
    let store = tmp.create();
    let ro = tmp.open_ro();
    ruleset_fixture(&store);

    let out = query("rule_fetch_applicable", &ro, &json!({})).expect("fetch");

    // The selection resolves; grouping is a one-element array (§3.2).
    assert_eq!(out["ruleset"], json!("rule.module.combat"));
    let modules = out["modules"].as_array().expect("modules array");
    assert_eq!(modules.len(), 1);
    let module = &modules[0];
    assert_eq!(module["module_id"], json!("rule.module.combat"));
    assert_eq!(module["label"], json!("Combat"));
    assert_eq!(module["provenance"], json!("baseline"));

    // Entries: found by lookup (never positional), full field set,
    // refs resolved to stable-id text, body round-tripped, provenance
    // distinguishing baseline vs campaign-authored content (§3.2).
    let entries = module["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 4);

    let attack = entry(entries, "rule.check.attack-roll");
    assert_eq!(attack["kind"], json!("check"));
    assert_eq!(attack["refs"], json!([]));
    assert_eq!(attack["body"], json!({ "formula": "2d6" }));
    assert_eq!(attack["provenance"], json!("baseline"));

    let opposed = entry(entries, "rule.check.opposed-strength");
    assert_eq!(opposed["kind"], json!("check"));
    assert_eq!(opposed["refs"], json!(["rule.check.attack-roll"]));
    assert_eq!(opposed["provenance"], json!("baseline"));

    let tracker = entry(entries, "rule.tracker.strength");
    assert_eq!(tracker["kind"], json!("tracker"));
    assert_eq!(tracker["provenance"], json!("campaign"));

    let procedure = entry(entries, "rule.procedure.stance-change");
    assert_eq!(procedure["kind"], json!("procedure"));
    assert_eq!(procedure["provenance"], json!("baseline"));

    // The unselected campaign module stays out of the result.
    assert!(
        modules
            .iter()
            .all(|m| m["module_id"] != json!("rule.module.fieldwork"))
    );
}

// --- 2. error paths -------------------------------------------------------------------

#[test]
fn fetch_applicable_error_paths_are_named() {
    // No selection at all.
    let tmp = TempStore::new("no-selection");
    let store = tmp.create();
    let ro = tmp.open_ro();
    let err = query("rule_fetch_applicable", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { tool, message }
            if *tool == "rule_fetch_applicable" && message.contains("no ruleset selected")),
        "expected named Query error, got {err:?}"
    );

    // Selection points at an undeclared module.
    set_manifest(&store, "selections.ruleset", "rule.module.absent").expect("select");
    let err = query("rule_fetch_applicable", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { message, .. } if message.contains("not declared")),
        "expected not-declared error, got {err:?}"
    );

    // Selection is present but not a valid rule id (stored-id parse path).
    set_manifest(&store, "selections.ruleset", "not-an-id").expect("select bad id");
    let err = query("rule_fetch_applicable", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(
            &err,
            McpError::Query { message, .. } if message.contains("stored ruleset id invalid")
        ),
        "expected invalid-stored-id error, got {err:?}"
    );
}

// --- 3. tracker_read delegation (T10 resolution) ----------------------------------------------

/// The deferral is RESOLVED (T10): `tracker_read`'s implementation
/// lives in the characters MCP (§4.1 stat state, 2026-12-12 §8.3
/// clarification) while the NAME stays pinned in the rules catalog.
/// Dispatching it now reaches the hosted implementation — empty args
/// yield the implementation's NAMED arg validation, never the old
/// "Phase 3/4" deferral and never `UnknownTool`. The full resolution
/// suite (happy path + named error paths) lives in `mcp_characters.rs`.
#[test]
fn tracker_read_dispatches_to_characters_implementation() {
    let tmp = TempStore::new("tracker");
    let _store = tmp.create();
    let ro = tmp.open_ro();
    let err = query("tracker_read", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, message }
            if *tool == "tracker_read" && message.contains("character_id")),
        "expected the characters implementation's arg validation, got {err:?}"
    );
}

// --- 4. dispatch hygiene -------------------------------------------------------------------

#[test]
fn unknown_tool_is_a_named_error() {
    let tmp = TempStore::new("unknown");
    let _store = tmp.create();
    let ro = tmp.open_ro();
    let err = query("not_a_tool", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::UnknownTool { name } if name == "not_a_tool"),
        "expected UnknownTool, got {err:?}"
    );
}

#[test]
fn extra_args_are_ignored_forward_compatible() {
    let tmp = TempStore::new("extra-args");
    let store = tmp.create();
    let ro = tmp.open_ro();
    ruleset_fixture(&store);
    // Phase 2 has no scene/simulation context; future contexts arrive as
    // extra keys and must not break the current query.
    let out = query(
        "rule_fetch_applicable",
        &ro,
        &json!({ "context": { "scene": "nowhere" } }),
    )
    .expect("fetch");
    assert_eq!(out["ruleset"], json!("rule.module.combat"));
}

/// The catalog stays metadata: the two §8.3 names are listed, and every
/// catalog name dispatches to something other than UnknownTool (named
/// InvalidArgs/Query = proof of dispatch; T11 catalog-hygiene pattern).
#[test]
fn catalog_matches_dispatch_surface() {
    let tmp = TempStore::new("catalog");
    let _store = tmp.create();
    let ro = tmp.open_ro();
    let names: Vec<&str> = mcp_common::rules::fetch_tools()
        .iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, vec!["rule_fetch_applicable", "tracker_read"]);
    for name in names {
        let err =
            query(name, &ro, &json!({})).expect_err("empty-args call must not succeed silently");
        assert!(
            !matches!(err, McpError::UnknownTool { .. }),
            "catalog name {name} must dispatch (got UnknownTool)"
        );
    }
}
