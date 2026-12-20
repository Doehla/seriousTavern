//! T12 integration suite (§3.2, §8.3 "Rules & checks"): the rules MCP
//! query path — `rule_fetch_applicable` over the manifest-selected
//! ruleset (module grouping, resolved refs, provenance pass-through),
//! `tracker_read`'s delegation to the characters MCP implementation
//! (T10 resolution of the 2026-12-12 deferral), and dispatch/catalog
//! hygiene. Expected values come from the seeded fixture data (the same
//! source the tool reads), and every error path is a NAMED error.
//!
//! 0014-T2 port: self-contained raw-SQL seeding via the shared support
//! module — the stored shapes are byte-identical to the server DAL
//! writes, and the query surface under test is `mcp_common` throughout.

use serde_json::json;

use mcp_common::McpError;
use mcp_common::rules::query;

mod support;
use support::{TempStore, seed_rule_entry, seed_rule_module, set_manifest};

// --- fixtures ------------------------------------------------------------------

/// Seed the ruleset fixture: a baseline module (`rule.module.combat`)
/// with three entries (two checks — the second referencing the first —
/// and one campaign-provenance tracker), plus a second campaign module
/// (`rule.module.fieldwork`) that stays OUT of the selection. Entries
/// seed in dependency order through the raw-SQL surface (the apply gate
/// is a write-path concern; the read path sees the stored rows).
fn ruleset_fixture(conn: &doltlite::Connection) {
    seed_rule_module(
        conn,
        "rule.module.combat",
        "Combat",
        &json!({ "version": 1 }),
        "baseline",
    )
    .expect("create combat module");
    seed_rule_module(
        conn,
        "rule.module.fieldwork",
        "Fieldwork",
        &json!({}),
        "campaign",
    )
    .expect("create fieldwork module");
    seed_rule_entry(
        conn,
        "rule.check.attack-roll",
        "rule.module.combat",
        &json!({ "formula": "2d6" }),
        &[],
        "baseline",
    )
    .expect("create attack-roll");
    seed_rule_entry(
        conn,
        "rule.check.opposed-strength",
        "rule.module.combat",
        &json!({ "formula": "opposed" }),
        &["rule.check.attack-roll"],
        "baseline",
    )
    .expect("create opposed-strength");
    seed_rule_entry(
        conn,
        "rule.tracker.strength",
        "rule.module.combat",
        &json!({ "min": 1 }),
        &[],
        "campaign",
    )
    .expect("create strength tracker");
    seed_rule_entry(
        conn,
        "rule.procedure.stance-change",
        "rule.module.combat",
        &json!({ "step": "declare" }),
        &[],
        "baseline",
    )
    .expect("create stance-change procedure");
    set_manifest(conn, "selections.ruleset", "rule.module.combat").expect("select ruleset");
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
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    ruleset_fixture(&rw);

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
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let err = query("rule_fetch_applicable", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { tool, message }
            if *tool == "rule_fetch_applicable" && message.contains("no ruleset selected")),
        "expected named Query error, got {err:?}"
    );

    // Selection points at an undeclared module.
    set_manifest(&rw, "selections.ruleset", "rule.module.absent").expect("select");
    let err = query("rule_fetch_applicable", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { message, .. } if message.contains("not declared")),
        "expected not-declared error, got {err:?}"
    );

    // Selection is present but not a valid rule id (stored-id parse path).
    set_manifest(&rw, "selections.ruleset", "not-an-id").expect("select bad id");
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
    let _rw = tmp.open_rw();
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
    let _rw = tmp.open_rw();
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
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    ruleset_fixture(&rw);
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
    let _rw = tmp.open_rw();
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
