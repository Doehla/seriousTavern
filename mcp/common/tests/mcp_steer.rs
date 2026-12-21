//! §8.2 dynamic sweep (0015-T3 §5.2): every steered id-error path is
//! exercised end-to-end through the real dispatch fns, asserting the
//! steered message EXACTLY (`core + " — " + recovery`). Deterministic:
//! empty `TempStore` (+ one seeded character for the tracker case),
//! fixed ids, no wall-clock. All sweep ids are well-formed under the
//! §1.2 grammar (slug `sweep-absent` matches SLUG_SEGMENT_PATTERN), so
//! unknown-but-well-formed ids reach the not-found paths — `EntityId::
//! parse` is grammar-only.
//!
//! Pair tables: Test A covers the 10 unknown-id (S1) pairs; Test B
//! covers ALL 18 malformed-id (S2) pairs; Test C pins the R1 silent-
//! failure rulings (unknown edge endpoints / belief subject anchors are
//! EMPTY results, never errors). A future 19th id field must extend
//! BOTH tables here and the lib.rs static guard in the same commit.

use serde_json::{Value, json};

use mcp_common::{McpError, calendar, characters, edges, items, narrative, orgs, rules};

mod support;
use support::{TempStore, seed_character};

// --- §2.3 recovery strings (verbatim; mirrors the lib.rs static guard) ----

const CHAR: &str =
    "discover valid ids with char_query (omit 'char_id' to list, or search by name_fragment)";
const ORG: &str =
    "discover valid ids with org_query (omit 'org_id' to list, or search by name_fragment)";
const ARC: &str =
    "discover valid ids with arc_query (omit 'id' for list mode, or search by name_fragment)";
const THREAD: &str =
    "discover valid ids with thread_query (omit 'id' for list mode, or search by name_fragment)";
const BELIEF: &str = "discover valid ids with belief_query (omit id for list mode)";
const REP: &str =
    "discover related reps with rep_query by 'holder' or 'faction' (no bare list view)";
const INVENTORY_CATALOG: &str =
    "discover catalog ids with inventory_query (search by name_fragment)";
const INVENTORY_OWNER: &str =
    "discover owner/scope ids with char_query/org_query (omit 'char_id'/'org_id' to list)";
const EVENT: &str = "discover event ids by inspecting a full day range (from_day/to_day) instead";
const EDGE: &str = "discover endpoint ids with edge_query (no 'root': list/filter mode)";
const TRACKER_CHARACTER: &str = "discover character ids with char_query (omit 'char_id' to list)";
const TRACKER_TRACKER: &str = "discover live tracker ids with rule_fetch_applicable";

/// The §1.2 grammar refusal for a 2-segment id (IdError Display).
const MALFORMED_2SEG: &str = "invalid id \"widget.x\": expected exactly 3 dot-separated segments";

// --- helpers ----------------------------------------------------------------

/// Assert a named Query error carrying the steered message exactly.
fn assert_query_steered(err: McpError, tool: &str, want: &str) {
    match &err {
        McpError::Query {
            tool: got_tool,
            message,
        } => {
            assert_eq!(*got_tool, tool, "wrong tool for steered Query: {err:?}");
            assert_eq!(*message, want, "steered Query message drifted");
        }
        other => panic!("{tool}: expected steered Query error, got {other:?}"),
    }
}

/// Assert a named InvalidArgs error carrying the steered message exactly.
fn assert_invalid_args_steered(err: McpError, tool: &str, want: &str) {
    match &err {
        McpError::InvalidArgs {
            tool: got_tool,
            message,
        } => {
            assert_eq!(
                *got_tool, tool,
                "wrong tool for steered InvalidArgs: {err:?}"
            );
            assert_eq!(*message, want, "steered InvalidArgs message drifted");
        }
        other => panic!("{tool}: expected steered InvalidArgs error, got {other:?}"),
    }
}

// --- Test A: unknown ids steer to named Query + recovery --------------------

#[test]
fn unknown_id_paths_all_steer() {
    let tmp = TempStore::new("steer-unknown");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_character(
        &rw,
        "char.npc.sweep",
        "Sweep",
        "npc",
        "campaign",
        &json!({}),
        &json!({}),
    )
    .expect("seed character");

    // char_query: unknown char_id.
    let err = characters::query(
        "char_query",
        &ro,
        &json!({ "char_id": "char.npc.sweep-absent" }),
    )
    .expect_err("unknown char must error");
    assert_query_steered(
        err,
        "char_query",
        &format!("character char.npc.sweep-absent not found — {CHAR}"),
    );

    // org_query: unknown org_id.
    let err = orgs::query("org_query", &ro, &json!({ "org_id": "org.x.sweep-absent" }))
        .expect_err("unknown org must error");
    assert_query_steered(
        err,
        "org_query",
        &format!("org org.x.sweep-absent not found — {ORG}"),
    );

    // arc_query: unknown id.
    let err = narrative::query("arc_query", &ro, &json!({ "id": "arc.main.sweep-absent" }))
        .expect_err("unknown arc must error");
    assert_query_steered(
        err,
        "arc_query",
        &format!("arc arc.main.sweep-absent not found — {ARC}"),
    );

    // thread_query: unknown id.
    let err = narrative::query(
        "thread_query",
        &ro,
        &json!({ "id": "thread.main.sweep-absent" }),
    )
    .expect_err("unknown thread must error");
    assert_query_steered(
        err,
        "thread_query",
        &format!("thread thread.main.sweep-absent not found — {THREAD}"),
    );

    // belief_query: unknown id.
    let err = narrative::query(
        "belief_query",
        &ro,
        &json!({ "id": "belief.x.sweep-absent" }),
    )
    .expect_err("unknown belief must error");
    assert_query_steered(
        err,
        "belief_query",
        &format!("belief belief.x.sweep-absent not found — {BELIEF}"),
    );

    // rep_query: unknown id.
    let err = narrative::query("rep_query", &ro, &json!({ "id": "rep.x.sweep-absent" }))
        .expect_err("unknown rep must error");
    assert_query_steered(
        err,
        "rep_query",
        &format!("rep rep.x.sweep-absent not found — {REP}"),
    );

    // inventory_query: unknown catalog_id.
    let err = items::query(
        "inventory_query",
        &ro,
        &json!({ "catalog_id": "item.catalog.sweep-absent" }),
    )
    .expect_err("unknown catalog item must error");
    assert_query_steered(
        err,
        "inventory_query",
        &format!("catalog item item.catalog.sweep-absent not found — {INVENTORY_CATALOG}"),
    );

    // event_schedule_inspect: unknown event_id.
    let err = calendar::query(
        "event_schedule_inspect",
        &ro,
        &json!({ "event_id": "event.x.sweep-absent" }),
    )
    .expect_err("unknown event must error");
    assert_query_steered(
        err,
        "event_schedule_inspect",
        &format!("event event.x.sweep-absent not found — {EVENT}"),
    );

    // tracker_read: unknown character_id (tracker_id well-formed so the
    // character lookup fires) — tracker-flavoured character recovery.
    let err = rules::query(
        "tracker_read",
        &ro,
        &json!({
            "character_id": "char.npc.sweep-absent",
            "tracker_id": "tracker.x.y",
        }),
    )
    .expect_err("unknown tracker character must error");
    assert_query_steered(
        err,
        "tracker_read",
        &format!("character char.npc.sweep-absent not found — {TRACKER_CHARACTER}"),
    );

    // tracker_read: seeded character + unknown tracker_id — the
    // not-live-rule-catalog core with the rule_fetch_applicable recovery.
    let err = rules::query(
        "tracker_read",
        &ro,
        &json!({
            "character_id": "char.npc.sweep",
            "tracker_id": "tracker.x.sweep-absent",
        }),
    )
    .expect_err("unknown tracker must error");
    assert_query_steered(
        err,
        "tracker_read",
        &format!(
            "tracker tracker.x.sweep-absent not a live rule.tracker.* entry in the rule catalog (§3.2) — {TRACKER_TRACKER}"
        ),
    );
}

// --- Test B: malformed ids steer to named InvalidArgs + recovery ------------

#[test]
fn malformed_id_paths_all_steer() {
    let tmp = TempStore::new("steer-malformed");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();

    // All 18 pairs: target field = "widget.x" (2 segments →
    // WrongSegmentCount), every other required field well-formed. All
    // refusals fire at parse time — before any store lookup — so the
    // empty store is sufficient.
    let cases: &[(&str, &str, Value, &str)] = &[
        (
            "char_query",
            "char_id",
            json!({ "char_id": "widget.x" }),
            CHAR,
        ),
        ("org_query", "org_id", json!({ "org_id": "widget.x" }), ORG),
        ("arc_query", "id", json!({ "id": "widget.x" }), ARC),
        ("thread_query", "id", json!({ "id": "widget.x" }), THREAD),
        ("belief_query", "id", json!({ "id": "widget.x" }), BELIEF),
        (
            "belief_query",
            "holder",
            json!({ "holder": "widget.x" }),
            BELIEF,
        ),
        ("rep_query", "id", json!({ "id": "widget.x" }), REP),
        ("rep_query", "holder", json!({ "holder": "widget.x" }), REP),
        (
            "rep_query",
            "faction",
            json!({ "faction": "widget.x" }),
            REP,
        ),
        (
            "inventory_query",
            "catalog_id",
            json!({ "catalog_id": "widget.x" }),
            INVENTORY_CATALOG,
        ),
        (
            "inventory_query",
            "owner_id",
            json!({ "owner_id": "widget.x" }),
            INVENTORY_OWNER,
        ),
        (
            "inventory_query",
            "scope_ref",
            json!({ "scope_ref": "widget.x" }),
            INVENTORY_OWNER,
        ),
        (
            "event_schedule_inspect",
            "event_id",
            json!({ "event_id": "widget.x" }),
            EVENT,
        ),
        ("edge_query", "root", json!({ "root": "widget.x" }), EDGE),
        ("edge_query", "from", json!({ "from": "widget.x" }), EDGE),
        ("edge_query", "to", json!({ "to": "widget.x" }), EDGE),
        (
            "tracker_read",
            "character_id",
            json!({ "character_id": "widget.x", "tracker_id": "tracker.x.y" }),
            TRACKER_CHARACTER,
        ),
        (
            "tracker_read",
            "tracker_id",
            json!({ "character_id": "char.npc.sweep", "tracker_id": "widget.x" }),
            TRACKER_TRACKER,
        ),
    ];
    assert_eq!(cases.len(), 18, "sweep must cover all 18 id fields");
    for (tool, field, args, recovery) in cases {
        let err = match *tool {
            "char_query" => characters::query(tool, &ro, args),
            "org_query" => orgs::query(tool, &ro, args),
            "arc_query" | "thread_query" | "belief_query" | "rep_query" => {
                narrative::query(tool, &ro, args)
            }
            "inventory_query" => items::query(tool, &ro, args),
            "event_schedule_inspect" => calendar::query(tool, &ro, args),
            "edge_query" => edges::query(tool, &ro, args),
            "tracker_read" => rules::query(tool, &ro, args),
            other => panic!("unhandled sweep tool {other}"),
        }
        .expect_err("malformed id must error");
        assert_invalid_args_steered(
            err,
            tool,
            &format!("{field}: {MALFORMED_2SEG} — {recovery}"),
        );
    }
}

// --- Test C: unknown endpoints are empty results, never errors --------------

#[test]
fn unknown_endpoints_are_empty_not_errors() {
    let tmp = TempStore::new("steer-empty-anchors");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();

    // edge derived mode: unknown root → empty traversal (R1).
    let out = edges::query(
        "edge_query",
        &ro,
        &json!({ "root": "char.npc.sweep-absent" }),
    )
    .expect("unknown root walks to an empty result");
    assert_eq!(out, json!([]));

    // edge filter mode: unknown from/to → empty (R1).
    let out = edges::query(
        "edge_query",
        &ro,
        &json!({ "from": "char.npc.sweep-absent" }),
    )
    .expect("unknown from filters to an empty result");
    assert_eq!(out, json!([]));
    let out = edges::query("edge_query", &ro, &json!({ "to": "char.npc.sweep-absent" }))
        .expect("unknown to filters to an empty result");
    assert_eq!(out, json!([]));

    // belief subject: unknown id-carrying anchor → empty filtered list
    // (grammar-only pass-through; no liveness gate in MCP, D4).
    let out = narrative::query(
        "belief_query",
        &ro,
        &json!({ "subject": { "kind": "char", "id": "char.npc.sweep-absent" } }),
    )
    .expect("unknown subject anchor filters to an empty result");
    assert_eq!(out, json!([]));
}
