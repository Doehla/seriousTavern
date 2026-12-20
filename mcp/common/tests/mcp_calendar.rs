//! 0014-T1 port of the 0011-T2/T11 calendar MCP query integration suite
//! (§3.4–§3.6, §8.3 "Calendar & events"): `calendar_read_date` over the
//! manifest-selected calendar surface, chronicle reads with
//! scope/type/visibility filtering, cross-day history ranges, and
//! planned-event inspection. Expected values are computed through the
//! same surfaces the tools use (never hardcoded), and every error path
//! is a NAMED error. Self-contained: fixtures seed via raw SQL through
//! the shared support module (0014-T1), never the server crate.

mod support;

use serde_json::json;

use mcp_common::McpError;
use mcp_common::calendar::query;
use mcp_common::shared::calendar_core::DeclaredCalendar;

use support::{
    ResourceReqSeed, TempStore, append_chronicle, day, declare_calendar, ev, init_play_state,
    scope_fixture, seed_catalog_item, seed_event, set_manifest, standard_7x12,
};

// --- fixtures ------------------------------------------------------------------

/// Calendar id fixture (§1.2): the original suite parsed this through
/// `EntityId::parse`; the port passes the plain string — the query
/// surface and the raw-SQL seeds take ids directly.
fn cal_id() -> &'static str {
    "cal.standard.std7x12"
}

/// Full `calendar_read_date` fixture: standard declaration, play state
/// at `day`, manifest selection pointing at it.
fn read_date_fixture(day: i64) -> (TempStore, doltlite::Connection) {
    let tmp = TempStore::new("read-date");
    let rw = tmp.open_rw();
    declare_calendar(&rw, cal_id(), &standard_7x12()).expect("declare");
    init_play_state(&rw, day).expect("init play state");
    set_manifest(&rw, "selections.calendar_module", "cal.standard.std7x12")
        .expect("select calendar");
    (tmp, rw)
}

/// Grammar-valid chronicle record payload (mirrors chronicle.rs fixture).
fn rec_payload(pass_id: &str, step_seq: usize) -> serde_json::Value {
    json!({ "note": format!("{pass_id}/{step_seq}") })
}

fn append_rec(
    conn: &doltlite::Connection,
    pass_id: &str,
    step_seq: usize,
    day: i64,
    scope: &str,
    rtype: &str,
) {
    append_chronicle(
        conn,
        pass_id,
        step_seq,
        day,
        scope,
        rtype,
        "player",
        &rec_payload(pass_id, step_seq),
    )
    .expect("append record");
}

// --- 1. calendar_read_date -------------------------------------------------------

#[test]
fn read_date_matches_selected_calendar_surface() {
    let (_tmp, _store) = read_date_fixture(5);
    let ro = _tmp.open_ro();
    let out = query("calendar_read_date", &ro, &json!({})).expect("read date");

    // Expected values come from the SAME surface the tool uses.
    let cal = DeclaredCalendar::new(standard_7x12());
    let date = day(5);
    assert_eq!(out["day"], json!(5));
    assert_eq!(
        out["player"],
        json!(cal.format_player(date).expect("player format"))
    );
    assert_eq!(
        out["in_fiction"],
        json!(cal.format_in_fiction(date).expect("in-fiction format"))
    );
    // Both renderings are present and non-empty, and differ (a date is
    // rendered two ways — never one string masquerading as both).
    assert!(out["player"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(out["in_fiction"].as_str().is_some_and(|s| !s.is_empty()));
    assert_ne!(out["player"], out["in_fiction"]);
}

#[test]
fn read_date_error_paths_are_named() {
    // No selection at all.
    let tmp = TempStore::new("rd-empty");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let err = query("calendar_read_date", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { tool, message }
            if *tool == "calendar_read_date" && message.contains("no calendar module")),
        "expected named Query error naming the missing selection, got {err:?}"
    );

    // Selection points at an undeclared calendar.
    set_manifest(&rw, "selections.calendar_module", "cal.standard.std7x12").expect("select");
    let err = query("calendar_read_date", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { message, .. } if message.contains("not declared")),
        "expected undeclared error, got {err:?}"
    );

    // Declared + selected, but no play state (no current date).
    declare_calendar(&rw, cal_id(), &standard_7x12()).expect("declare");
    let err = query("calendar_read_date", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { message, .. } if message.contains("no current in-game date")),
        "expected missing-play-state error, got {err:?}"
    );
}

// --- 2. event_list_for_day --------------------------------------------------------

#[test]
fn list_for_day_filters_by_day_scope_rtype_visibility() {
    let tmp = TempStore::new("list-day");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    append_rec(&rw, "pass-a", 0, 1, "town", "combat");
    append_rec(&rw, "pass-a", 1, 1, "town", "lore");
    append_chronicle(
        &rw,
        "pass-b",
        0,
        1,
        "town",
        "combat",
        "gm",
        &rec_payload("pass-b", 0),
    )
    .expect("append gm record");
    append_rec(&rw, "pass-b", 1, 2, "marches", "combat");

    // Exact day + scope: all three day-1 town records (unfiltered recall
    // is unchanged by the visibility layer — §1.1, it never deletes).
    let out = query(
        "event_list_for_day",
        &ro,
        &json!({ "day": 1, "scope": "town" }),
    )
    .expect("query");
    assert_eq!(out.as_array().expect("array").len(), 3);

    // Player visibility ceiling excludes the GM-tagged record.
    let out = query(
        "event_list_for_day",
        &ro,
        &json!({ "day": 1, "scope": "town", "visibility": "player" }),
    )
    .expect("query");
    assert_eq!(out.as_array().expect("array").len(), 2);

    // GM ceiling sees everything (all three day-1 town records).
    let out = query(
        "event_list_for_day",
        &ro,
        &json!({ "day": 1, "scope": "town", "visibility": "gm" }),
    )
    .expect("query");
    assert_eq!(out.as_array().expect("array").len(), 3);

    // rtype narrowing + limit cap.
    let out = query(
        "event_list_for_day",
        &ro,
        &json!({ "day": 1, "rtype": "lore", "limit": 5 }),
    )
    .expect("query");
    let arr = out.as_array().expect("array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["rtype"], json!("lore"));

    // Record shape carries the full §1.5 field set.
    let out = query(
        "event_list_for_day",
        &ro,
        &json!({ "day": 2, "scope": "marches" }),
    )
    .expect("query");
    let rec0 = &out.as_array().expect("array")[0];
    for field in [
        "pass_id",
        "step_seq",
        "day",
        "scope",
        "rtype",
        "payload",
        "visibility",
        "provenance",
    ] {
        assert!(rec0.get(field).is_some(), "missing field {field}");
    }
    assert_eq!(rec0["pass_id"], json!("pass-b"));
    assert_eq!(rec0["visibility"], json!("player"));
    assert_eq!(rec0["provenance"], json!("simulated"));
}

#[test]
fn list_for_day_requires_day() {
    let tmp = TempStore::new("list-missing");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    let err = query("event_list_for_day", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, message }
            if *tool == "event_list_for_day" && message.contains("day")),
        "expected named InvalidArgs naming 'day', got {err:?}"
    );
}

// --- 3. event_history_query --------------------------------------------------------

#[test]
fn history_query_range_and_rtype() {
    let tmp = TempStore::new("history");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    for d in 1..=5 {
        append_rec(&rw, "pass-a", d as usize, d, "town", "combat");
    }
    append_rec(&rw, "pass-b", 0, 3, "town", "lore");

    // Inclusive range 2..=4: three combat records + one lore record.
    let out = query(
        "event_history_query",
        &ro,
        &json!({ "from_day": 2, "to_day": 4 }),
    )
    .expect("query");
    assert_eq!(out.as_array().expect("array").len(), 4);

    // rtype narrowing within the range: only the lore record.
    let out = query(
        "event_history_query",
        &ro,
        &json!({ "from_day": 2, "to_day": 4, "rtype": "lore" }),
    )
    .expect("query");
    let arr = out.as_array().expect("array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["rtype"], json!("lore"));

    // "what happened on day N" = from_day == to_day.
    let out = query(
        "event_history_query",
        &ro,
        &json!({ "from_day": 3, "to_day": 3, "scope": "town" }),
    )
    .expect("query");
    assert_eq!(out.as_array().expect("array").len(), 2);

    // Reversed range is a named invalid-args error.
    let err = query(
        "event_history_query",
        &ro,
        &json!({ "from_day": 4, "to_day": 2 }),
    )
    .expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, .. } if *tool == "event_history_query"),
        "expected named InvalidArgs, got {err:?}"
    );
}

// --- 4. event_schedule_inspect -------------------------------------------------------

#[test]
fn schedule_inspect_roundtrip_by_id_and_range() {
    let tmp = TempStore::new("schedule");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    scope_fixture(&rw).expect("scope fixture");
    // T5 seam flip: item-domain resource reqs resolve against live
    // catalog rows — seed the ref before creating the event.
    seed_catalog_item(&rw, "item.catalog.torch").expect("seed catalog item");

    let mut e = ev("event.main.feast", 3);
    e.window_start = Some(day(2));
    e.window_end = Some(day(4));
    e.prereqs = vec!["pred.check.attack-roll".to_string()];
    e.resource_reqs = vec![ResourceReqSeed {
        id: "item.catalog.torch".to_string(),
        qty: Some(2),
    }];
    seed_event(&rw, &e).expect("create event");
    seed_event(&rw, &ev("event.main.patrol", 9)).expect("create second event");

    // By id: exactly one element, full §3.6 field set, dates as day
    // numbers, flags/prereqs/resources round-tripped.
    let out = query(
        "event_schedule_inspect",
        &ro,
        &json!({ "event_id": "event.main.feast" }),
    )
    .expect("query");
    let arr = out.as_array().expect("array");
    assert_eq!(arr.len(), 1);
    let rec0 = &arr[0];
    assert_eq!(rec0["event_id"], json!("event.main.feast"));
    assert_eq!(rec0["scope_anchor"], json!("scope.region.theland"));
    assert_eq!(rec0["scheduled_day"], json!(3));
    assert_eq!(rec0["window_start"], json!(2));
    assert_eq!(rec0["window_end"], json!(4));
    assert_eq!(rec0["player_agreed"], json!(false));
    assert_eq!(rec0["undecided"], json!(false));
    assert_eq!(rec0["world_event"], json!(false));
    assert_eq!(rec0["visibility"], json!("player"));
    assert_eq!(rec0["prereqs"], json!(["pred.check.attack-roll"]));
    assert_eq!(
        rec0["resource_reqs"],
        json!([{ "id": "item.catalog.torch", "qty": 2 }])
    );

    // By range: both events (days 2..=9); scope filter is client-side.
    let out = query(
        "event_schedule_inspect",
        &ro,
        &json!({ "from_day": 1, "to_day": 9 }),
    )
    .expect("query");
    assert_eq!(out.as_array().expect("array").len(), 2);
    // The full field set round-trips on the range path too: the
    // windowless patrol event's optional bounds serialize as null
    // (QA addition: pins D5's window None case + world_event flag).
    let patrol = out
        .as_array()
        .expect("array")
        .iter()
        .find(|r| r["event_id"] == json!("event.main.patrol"))
        .expect("patrol present in range result");
    assert!(patrol["window_start"].is_null());
    assert!(patrol["window_end"].is_null());
    assert_eq!(patrol["world_event"], json!(false));
    let out = query(
        "event_schedule_inspect",
        &ro,
        &json!({ "from_day": 1, "to_day": 4 }),
    )
    .expect("query");
    assert_eq!(out.as_array().expect("array").len(), 1); // only the feast
    let out = query(
        "event_schedule_inspect",
        &ro,
        &json!({ "from_day": 1, "to_day": 9, "scope": "scope.region.marches" }),
    )
    .expect("query");
    assert_eq!(out.as_array().expect("array").len(), 0); // no marches-anchored events

    // Unknown id: named Query error, not a panic or empty array.
    let err = query(
        "event_schedule_inspect",
        &ro,
        &json!({ "event_id": "event.main.absent" }),
    )
    .expect_err("must error");
    assert!(
        matches!(&err, McpError::Query { tool, .. } if *tool == "event_schedule_inspect"),
        "expected named Query error, got {err:?}"
    );

    // Neither id nor a full range: named invalid-args error.
    let err = query("event_schedule_inspect", &ro, &json!({})).expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { .. }),
        "expected named InvalidArgs, got {err:?}"
    );

    // Present-but-non-string event_id is named as such (not silently
    // routed to the range path).
    let err =
        query("event_schedule_inspect", &ro, &json!({ "event_id": 7 })).expect_err("must error");
    assert!(
        matches!(&err, McpError::InvalidArgs { message, .. } if message.contains("event_id")),
        "expected InvalidArgs naming event_id, got {err:?}"
    );
}

// --- 5. dispatch hygiene ----------------------------------------------------------------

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
fn malformed_args_are_named_invalid() {
    let tmp = TempStore::new("bad-args");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    // Non-integer day.
    let err =
        query("event_list_for_day", &ro, &json!({ "day": "yesterday" })).expect_err("must error");
    assert!(matches!(&err, McpError::InvalidArgs { .. }));
    // Non-string scope.
    let err =
        query("event_list_for_day", &ro, &json!({ "day": 1, "scope": 7 })).expect_err("must error");
    assert!(matches!(&err, McpError::InvalidArgs { .. }));
    // Unknown visibility value.
    let err = query(
        "event_list_for_day",
        &ro,
        &json!({ "day": 1, "visibility": "mortal" }),
    )
    .expect_err("must error");
    assert!(matches!(&err, McpError::InvalidArgs { .. }));
    // Non-integer limit.
    let err = query(
        "event_list_for_day",
        &ro,
        &json!({ "day": 1, "limit": "many" }),
    )
    .expect_err("must error");
    assert!(matches!(&err, McpError::InvalidArgs { .. }));
}

/// The catalog stays metadata and matches the dispatch surface: the four
/// §8.3 names are listed, and every listed name routes to a handler —
/// none yields `UnknownTool` (an empty-args call may still fail with a
/// named InvalidArgs/Query error; that proves the name dispatched). No
/// W-class tools leak into the catalog.
#[test]
fn catalog_matches_dispatch_surface() {
    let names: Vec<&str> = mcp_common::calendar::fetch_tools()
        .iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(
        names,
        vec![
            "calendar_read_date",
            "event_list_for_day",
            "event_history_query",
            "event_schedule_inspect"
        ]
    );

    let tmp = TempStore::new("catalog-dispatch");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    for name in names {
        let out = query(name, &ro, &json!({}));
        match out {
            Ok(_) => panic!("{name} dispatched but returned Ok on empty args"),
            Err(err) => assert!(
                !matches!(err, McpError::UnknownTool { .. }),
                "{name} is catalog-listed but dispatch says UnknownTool: {err}"
            ),
        }
    }
}
