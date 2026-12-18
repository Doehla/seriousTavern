//! T10 integration suite (§4.1, §8.3 "Characters"): the characters MCP
//! query path — `char_query` get/list over §4.1 character state with
//! the §1.6 audience seam (live `body.secrets` filtering) — plus
//! `tracker_read`'s RESOLVED character-stat lookup (hosted here,
//! dispatched from the rules MCP per the 2026-12-12 §8.3
//! clarification) and dispatch/catalog hygiene. Expected values come
//! from the seeded fixture data, and every error path is a NAMED error.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use mcp_common::{McpError, characters, rules};
use serious_tavern::characters::{Provenance as CharProvenance, create_character};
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
            "st-mcp-characters-{}-{}-{}.doltlite",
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
    EntityId::parse(raw).expect("valid characters-suite id")
}

/// Seed one campaign character with an explicit body/stats (§4.1).
fn seed_char(store: &Store, raw: &str, label: &str, body: Value, stats: Value) -> EntityId {
    let cid = id(raw);
    create_character(
        store,
        &cid,
        "npc",
        CharProvenance::Campaign,
        None,
        label,
        &body,
        &stats,
        None,
        None,
        None,
    )
    .expect("seed character");
    cid
}

/// Seed the rule-catalog tracker fixture (§3.2): one module, one
/// `rule.tracker.*` entry (the live-catalog target for `tracker_read`),
/// and one `rule.check.*` entry (the wrong-kind case).
fn seed_rule_catalog(store: &Store) {
    create_module(
        store,
        &id("rule.module.combat"),
        "Combat",
        &json!({ "version": 1 }),
        Provenance::Baseline,
    )
    .expect("create combat module");
    create_entry(
        store,
        &id("rule.tracker.strength"),
        &id("rule.module.combat"),
        &json!({ "min": 1 }),
        &[],
        Provenance::Baseline,
    )
    .expect("create strength tracker");
    create_entry(
        store,
        &id("rule.check.attack-roll"),
        &id("rule.module.combat"),
        &json!({ "formula": "2d6" }),
        &[],
        Provenance::Baseline,
    )
    .expect("create attack-roll check");
}

// --- 1. char_query: list -----------------------------------------------------------------

#[test]
fn char_query_empty_store_returns_empty_list() {
    let tmp = TempStore::new("empty");
    let _store = tmp.create();
    let ro = tmp.open_ro();
    let out = characters::query("char_query", &ro, &json!({})).expect("list");
    assert_eq!(out, json!([]));
}

#[test]
fn char_query_lists_characters_in_id_order() {
    let tmp = TempStore::new("list");
    let store = tmp.create();
    let ro = tmp.open_ro();
    seed_char(&store, "char.npc.b", "Bran", json!({}), json!({}));
    seed_char(&store, "char.npc.a", "Aria", json!({}), json!({}));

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
    let store = tmp.create();
    let ro = tmp.open_ro();
    seed_char(
        &store,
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    seed_char(
        &store,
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
    let _store = tmp.create();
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    seed_rule_catalog(&store);
    seed_char(
        &store,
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    seed_rule_catalog(&store);
    seed_char(
        &store,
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
    seed_char(&store, "char.npc.empty", "Empty", json!({}), json!({}));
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

// --- 6. dispatch hygiene ---------------------------------------------------------------------------

#[test]
fn unknown_tool_is_a_named_error() {
    let tmp = TempStore::new("unknown");
    let _store = tmp.create();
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
    let _store = tmp.create();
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
