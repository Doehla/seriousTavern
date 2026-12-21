//! T10 integration suite (§4.1, §8.3 "Characters"): the characters MCP
//! query path — `char_query` get/list over §4.1 character state with
//! the §1.6 audience seam (live `body.secrets` filtering) — plus
//! `tracker_read`'s RESOLVED character-stat lookup (hosted here,
//! dispatched from the rules MCP per the 2026-12-12 §8.3
//! clarification) and dispatch/catalog hygiene. Expected values come
//! from the seeded fixture data, and every error path is a NAMED error.
//!
//! 0014-T2 port: self-contained raw-SQL seeding via the shared support
//! module — the stored shapes are byte-identical to the server DAL
//! writes, and the query surface under test is `mcp_common` throughout.

use serde_json::{Value, json};

use mcp_common::{McpError, characters, rules};

mod support;
use support::{TempStore, seed_character, seed_rule_entry, seed_rule_module};

// --- fixtures ------------------------------------------------------------------

/// Seed one campaign character with an explicit body/stats (§4.1).
fn seed_char(conn: &doltlite::Connection, raw: &str, label: &str, body: Value, stats: Value) {
    seed_character(conn, raw, label, "npc", "campaign", &body, &stats).expect("seed character");
}

/// Seed the rule-catalog tracker fixture (§3.2): one module, one
/// `rule.tracker.*` entry (the live-catalog target for `tracker_read`),
/// and one `rule.check.*` entry (the wrong-kind case).
fn seed_rule_catalog(conn: &doltlite::Connection) {
    seed_rule_module(
        conn,
        "rule.module.combat",
        "Combat",
        &json!({ "version": 1 }),
        "baseline",
    )
    .expect("create combat module");
    seed_rule_entry(
        conn,
        "rule.tracker.strength",
        "rule.module.combat",
        &json!({ "min": 1 }),
        &[],
        "baseline",
    )
    .expect("create strength tracker");
    seed_rule_entry(
        conn,
        "rule.check.attack-roll",
        "rule.module.combat",
        &json!({ "formula": "2d6" }),
        &[],
        "baseline",
    )
    .expect("create attack-roll check");
}

// --- 1. char_query: list -----------------------------------------------------------------

#[test]
fn char_query_empty_store_returns_empty_list() {
    let tmp = TempStore::new("empty");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let out = characters::query("char_query", &ro, &json!({})).expect("list");
    assert_eq!(out, json!([]));
}

#[test]
fn char_query_lists_characters_in_id_order() {
    let tmp = TempStore::new("list");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.b", "Bran", json!({}), json!({}));
    seed_char(&rw, "char.npc.a", "Aria", json!({}), json!({}));

    let out = characters::query("char_query", &ro, &json!({})).expect("list");
    let records = out.as_array().expect("array");
    assert_eq!(records.len(), 2);
    // DAL list surface orders by id (deterministic).
    assert_eq!(records[0]["id"], json!("char.npc.a"));
    assert_eq!(records[1]["id"], json!("char.npc.b"));
    // Full §4.1 field set on each record.
    assert_eq!(records[0]["label"], json!("Aria"));
    assert_eq!(records[0]["kind"], json!("npc"));
    assert_eq!(records[0]["provenance"], json!("campaign"));
    assert!(records[0].get("body").is_some());
    assert!(records[0].get("stats").is_some());
}

// --- 2. char_query: get-by-id ----------------------------------------------------------------

#[test]
fn char_query_get_by_id_and_not_found() {
    let tmp = TempStore::new("get");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(
        &rw,
        "char.npc.hero",
        "Hero",
        json!({ "basics": { "name": "Hero" } }),
        json!({ "rule.tracker.strength": 15 }),
    );

    let out =
        characters::query("char_query", &ro, &json!({ "char_id": "char.npc.hero" })).expect("get");
    assert_eq!(out["id"], json!("char.npc.hero"));
    assert_eq!(out["label"], json!("Hero"));
    assert_eq!(out["stats"], json!({ "rule.tracker.strength": 15 }));

    // Not-found is a NAMED Query error (schedule_inspect precedent).
    let err = characters::query("char_query", &ro, &json!({ "char_id": "char.npc.absent" }))
        .expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { tool, message }
            if *tool == "char_query" && message.contains("char.npc.absent not found")),
        "expected named not-found error, got {err:?}"
    );
}

// --- 3. char_query: audience seam (live secrets filtering) ------------------------------

#[test]
fn char_query_audience_filters_secrets() {
    let tmp = TempStore::new("audience");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(
        &rw,
        "char.npc.smith",
        "Smith",
        json!({
            "secrets": [
                { "text": "owes the guild a debt", "visibility": "gm" },
                { "text": "hides a broken blade", "visibility": "player" }
            ]
        }),
        json!({}),
    );

    let secrets = |audience: Value| -> Value {
        characters::query(
            "char_query",
            &ro,
            &json!({ "char_id": "char.npc.smith", "audience": audience }),
        )
        .expect("get")["body"]["secrets"]
            .clone()
    };

    // GM view (no audience): everything.
    assert_eq!(secrets(json!(null)).as_array().unwrap().len(), 2);
    let out =
        characters::query("char_query", &ro, &json!({ "char_id": "char.npc.smith" })).expect("get");
    assert_eq!(out["body"]["secrets"].as_array().unwrap().len(), 2);

    // Player audience: player-facing secrets only (§1.6 restriction
    // order — the gm-tagged secret is filtered out at the DAL).
    let player_secrets = secrets(json!("player"));
    assert_eq!(player_secrets.as_array().unwrap().len(), 1);
    assert_eq!(player_secrets[0]["text"], json!("hides a broken blade"));

    // GM audience: everything.
    assert_eq!(secrets(json!("gm")).as_array().unwrap().len(), 2);

    // Garbage audience is a NAMED InvalidArgs (calendar precedent).
    let err = characters::query(
        "char_query",
        &ro,
        &json!({ "char_id": "char.npc.smith", "audience": "alien" }),
    )
    .expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, message }
            if *tool == "char_query" && message.contains("unknown visibility 'alien'")),
        "expected named InvalidArgs, got {err:?}"
    );
}

// --- 4. char_query: bad args -------------------------------------------------------------------

#[test]
fn char_query_bad_args_are_named() {
    let tmp = TempStore::new("bad-args");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    // Wrong-typed char_id must not silently fall through to the list.
    let err =
        characters::query("char_query", &ro, &json!({ "char_id": 42 })).expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, .. } if *tool == "char_query"),
        "expected named InvalidArgs, got {err:?}"
    );
    // Malformed id.
    let err = characters::query("char_query", &ro, &json!({ "char_id": "not-an-id" }))
        .expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, .. } if *tool == "char_query"),
        "expected named InvalidArgs, got {err:?}"
    );
}

// --- 5. tracker_read: resolved character-stat lookup ------------------------------------------

#[test]
fn tracker_read_resolves_character_stat() {
    let tmp = TempStore::new("tracker-happy");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_rule_catalog(&rw);
    seed_char(
        &rw,
        "char.npc.hero",
        "Hero",
        json!({}),
        json!({ "rule.tracker.strength": 15 }),
    );

    // Dispatched through the RULES MCP (the name stays pinned there;
    // the implementation is hosted in characters — §8.3 clarification
    // 2026-12-12).
    let out = rules::query(
        "tracker_read",
        &ro,
        &json!({
            "character_id": "char.npc.hero",
            "tracker_id": "rule.tracker.strength",
        }),
    )
    .expect("tracker read");
    assert_eq!(out["character_id"], json!("char.npc.hero"));
    assert_eq!(out["tracker_id"], json!("rule.tracker.strength"));
    assert_eq!(out["value"], json!(15));
    // The CHARACTER's label/kind ride along (RuleEntry carries no label;
    // its `kind` is the entry kind, not the character's).
    assert_eq!(out["label"], json!("Hero"));
    assert_eq!(out["kind"], json!("npc"));
}

#[test]
fn tracker_read_error_paths_are_named() {
    let tmp = TempStore::new("tracker-errors");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_rule_catalog(&rw);
    seed_char(
        &rw,
        "char.npc.hero",
        "Hero",
        json!({}),
        json!({ "rule.tracker.strength": 15 }),
    );
    let call = |args: Value| rules::query("tracker_read", &ro, &args);
    let named = |err: McpError, variant: fn(&McpError) -> bool| {
        assert!(variant(&err), "unexpected error shape: {err:?}");
    };

    // Missing / wrong-typed args.
    named(
        call(json!({})).expect_err("must error"),
        |e| matches!(e, McpError::InvalidArgs { tool, .. } if *tool == "tracker_read"),
    );
    named(
        call(json!({ "character_id": "char.npc.hero" })).expect_err("must error"),
        |e| matches!(e, McpError::InvalidArgs { tool, .. } if *tool == "tracker_read"),
    );
    named(
        call(json!({ "character_id": 7, "tracker_id": "rule.tracker.strength" }))
            .expect_err("must error"),
        |e| matches!(e, McpError::InvalidArgs { tool, .. } if *tool == "tracker_read"),
    );

    // Unknown character.
    named(
        call(json!({
            "character_id": "char.npc.absent",
            "tracker_id": "rule.tracker.strength",
        }))
        .expect_err("must error"),
        |e| {
            matches!(e, McpError::Query { tool, message }
                if *tool == "tracker_read" && message.contains("char.npc.absent not found"))
        },
    );

    // Tracker id not live in the rule catalog (§3.2 cross-domain gate).
    named(
        call(json!({
            "character_id": "char.npc.hero",
            "tracker_id": "rule.tracker.absent",
        }))
        .expect_err("must error"),
        |e| {
            matches!(e, McpError::Query { tool, message }
                if *tool == "tracker_read" && message.contains("not a live rule.tracker.* entry"))
        },
    );

    // Live catalog entry, WRONG KIND (a check, not a tracker).
    named(
        call(json!({
            "character_id": "char.npc.hero",
            "tracker_id": "rule.check.attack-roll",
        }))
        .expect_err("must error"),
        |e| {
            matches!(e, McpError::Query { tool, message }
                if *tool == "tracker_read" && message.contains("not a rule.tracker.* entry"))
        },
    );

    // Live tracker, but the character's stats lack the key — fail-loud,
    // never a silent null.
    seed_char(&rw, "char.npc.empty", "Empty", json!({}), json!({}));
    named(
        call(json!({
            "character_id": "char.npc.empty",
            "tracker_id": "rule.tracker.strength",
        }))
        .expect_err("must error"),
        |e| {
            matches!(e, McpError::Query { tool, message }
                if *tool == "tracker_read" && message.contains("has no value for tracker"))
        },
    );
}

// --- 6. char_query: name-fragment search (0015-T2) ----------------------------------------------

/// `name_fragment` narrows the list by case-insensitive label substring
/// (0015-T2 §6.4): matching is case-insensitive, `%`/`_` are LITERAL
/// (Rust-side matching, never SQL LIKE), no-match is an empty array,
/// results keep pk (id) order regardless of insertion order, and the
/// param is IGNORED in get-by-id mode (never parsed — even a
/// wrong-typed value is fine there).
#[test]
fn char_query_name_fragment_search() {
    let tmp = TempStore::new("search");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    // Insertion order deliberately DIFFERS from id order: the pk-order
    // assertion below proves ORDER BY id, not insertion order.
    seed_char(
        &rw,
        "char.grace.hopper",
        "grace hopper",
        json!({ "basics": { "name": "grace hopper" } }),
        json!({}),
    );
    seed_char(
        &rw,
        "char.ada.lovelace",
        "Ada Lovelace",
        json!({ "basics": { "name": "Ada Lovelace" } }),
        json!({}),
    );
    seed_char(
        &rw,
        "char.guard.percent",
        "100% Guard",
        json!({ "basics": { "name": "100% Guard" } }),
        json!({}),
    );

    let search = |frag: Value| {
        characters::query("char_query", &ro, &json!({ "name_fragment": frag })).expect("search")
    };
    let ids = |out: &Value| -> Vec<String> {
        out.as_array()
            .expect("array")
            .iter()
            .map(|r| r["id"].as_str().expect("id").to_string())
            .collect()
    };

    // Case-insensitive substring match.
    let out = search(json!("lovelace"));
    assert_eq!(ids(&out), vec!["char.ada.lovelace"]);
    let out = search(json!("LOVELACE"));
    assert_eq!(ids(&out), vec!["char.ada.lovelace"], "case-insensitive");

    // No match → empty array (never an error).
    assert_eq!(search(json!("zzz")), json!([]));

    // Wildcards are LITERAL: "100%" matches the label verbatim,
    // "100x" does not (Rust-side matching, not SQL LIKE).
    let out = search(json!("100%"));
    assert_eq!(ids(&out), vec!["char.guard.percent"]);
    assert_eq!(search(json!("100x")), json!([]));

    // pk order: "a" (case-insensitive) matches all three labels
    // (Ada, grAce, GUard); the result follows ORDER BY id, not the
    // insertion order above (grace, ada, guard).
    let out = search(json!("a"));
    assert_eq!(
        ids(&out),
        vec![
            "char.ada.lovelace",
            "char.grace.hopper",
            "char.guard.percent"
        ],
        "pk order, not insertion order"
    );

    // Get-by-id mode: the fragment is IGNORED (the id branch returns
    // first — name_fragment is never parsed, §3).
    let out = characters::query(
        "char_query",
        &ro,
        &json!({ "char_id": "char.ada.lovelace", "name_fragment": "zzz" }),
    )
    .expect("get");
    assert_eq!(out["id"], json!("char.ada.lovelace"));
    // A non-string fragment is likewise NOT an error in get-by-id mode
    // (the param is never parsed there).
    let out = characters::query(
        "char_query",
        &ro,
        &json!({ "char_id": "char.ada.lovelace", "name_fragment": 42 }),
    )
    .expect("get");
    assert_eq!(out["id"], json!("char.ada.lovelace"));
}

// --- 7. dispatch hygiene ---------------------------------------------------------------------------

#[test]
fn unknown_tool_is_a_named_error() {
    let tmp = TempStore::new("unknown");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let err = characters::query("not_a_tool", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::UnknownTool { name } if name == "not_a_tool"),
        "expected UnknownTool, got {err:?}"
    );
}

/// The catalog stays metadata: the §8.3 name is listed, and every
/// catalog name dispatches to something other than UnknownTool
/// (T11 catalog-hygiene pattern). DEVIATION from the mcp_rules suite:
/// `char_query` with empty args legitimately SUCCEEDS on an empty
/// store (empty list), so dispatch is proven by Ok OR a named error.
#[test]
fn catalog_matches_dispatch_surface() {
    let tmp = TempStore::new("catalog");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let names: Vec<&str> = characters::fetch_tools().iter().map(|t| t.name).collect();
    assert_eq!(names, vec!["char_query"]);
    for name in names {
        match characters::query(name, &ro, &json!({})) {
            Ok(_) => {}
            Err(err) => assert!(
                !matches!(err, McpError::UnknownTool { .. }),
                "catalog name {name} must dispatch (got UnknownTool)"
            ),
        }
    }
}
