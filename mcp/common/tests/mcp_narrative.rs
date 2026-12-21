//! T6b integration suite (§8.3 "Narrative (§5.)" R-class MCP read
//! paths): `arc_query` / `thread_query` / `belief_query` / `rep_query`
//! over the T6a narrative seam — list/get/filtered modes, derived
//! thread clock + deadline faces (injected `current_day`, never a wall
//! clock), evidence faces on belief reads, standing projections on rep
//! reads, audience (§1.6) filtering, and NAMED refusal errors
//! throughout (D5/D8).
//!
//! 0014-T3 port: self-contained raw-SQL seeding via the shared support
//! module — the stored shapes are byte-identical to the server DAL
//! writes, and the query surface under test is `mcp_common` throughout.

use serde_json::{Value, json};

use mcp_common::{McpError, narrative};

mod support;
use support::{
    TempStore, append_chronicle, retire_rep, seed_arc, seed_belief, seed_belief_evidence,
    seed_character, seed_rep, seed_thread,
};

// --- fixtures ------------------------------------------------------------------

/// Seed one campaign character (holder/liveness fixture — the original
/// suite's `seed_char`: kind "npc", campaign provenance, minimal body).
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

/// Seed one live org (faction/holder liveness fixture — the original
/// suite's `seed_org`: kind "faction", campaign provenance, the
/// `OrgStructure::default()` / empty-membership / `CohesionInputs::
/// default()` blobs, cohesion "stable").
fn seed_org(conn: &doltlite::Connection, raw: &str, label: &str) {
    support::seed_org(
        conn,
        raw,
        "faction",
        label,
        "Fixture org.",
        "campaign",
        None,
        None,
        "player",
        &default_org_structure(),
        &json!([]),
        &default_cohesion_inputs(),
        "stable",
    )
    .expect("seed org");
}

/// `OrgStructure::default()`'s stored blob (server/src/orgs/types.rs:
/// leadership + offices, all `#[serde(default)]` empty collections).
fn default_org_structure() -> Value {
    json!({ "leadership": [], "offices": {} })
}

/// The default cohesion-input blob (§4.3/D3): every list empty, shaped
/// exactly like the server DAL's serde serialization of
/// `CohesionInputs::default()` (mcp_orgs.rs precedent).
fn default_cohesion_inputs() -> Value {
    json!({
        "stock": [],
        "conflicts": [],
        "pressure": { "events": [], "scopes": [] },
        "rep": [],
    })
}

/// Append one grammar-valid chronicle record fixture (the original
/// suite's `rec` + `chronicle_append`: word-segment scope, literal day
/// 1, player visibility, simulated provenance — the support helper
/// hardcodes the lowercase stored tokens).
fn rec(conn: &doltlite::Connection, pass_id: &str, step_seq: usize, rtype: &str, payload: Value) {
    append_chronicle(
        conn, pass_id, step_seq, 1, "town", rtype, "player", &payload,
    )
    .expect("append chronicle record");
}

/// Assert a refusal is a NAMED McpError and hand it back.
fn named_err(res: Result<Value, McpError>) -> McpError {
    res.expect_err("must be a named refusal, never a value")
}

/// The `id` column of a list-mode result, in row order.
fn ids_of(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("list mode returns an array")
        .iter()
        .map(|row| row["id"].as_str().expect("row id").to_string())
        .collect()
}

// --- 1. catalog pin (D7/D8 test 1) ------------------------------------------------

/// The narrative seam advertises EXACTLY the four §8.3 R tools, in
/// catalog order, each with a non-empty summary — and none of the four
/// W siblings (`arc_status_update`, `thread_progress`, `belief_disclose`,
/// `rep_adjust`; deferred to §9, 0008-D1).
#[test]
fn catalog_pins_the_four_r_tools_and_the_absence_of_w_tools() {
    let names: Vec<&str> = narrative::fetch_tools().iter().map(|t| t.name).collect();
    assert_eq!(
        names,
        vec!["arc_query", "thread_query", "belief_query", "rep_query"],
        "exact catalog name set + registration order"
    );
    for tool in narrative::fetch_tools() {
        assert!(
            !tool.summary.is_empty(),
            "{} must carry a summary",
            tool.name
        );
        for w in [
            "arc_status_update",
            "thread_progress",
            "belief_disclose",
            "rep_adjust",
        ] {
            assert_ne!(tool.name, w, "W tool {w} must NOT be advertised");
        }
    }
}

// --- 2. arc_query: visibility faces (D8 tests 2-4, R2 both faces) ----------------

/// `arc_query` list mode: absent audience → unfiltered GM view (BOTH
/// faces); `audience: "player"` hides `gm`-tagged arcs (§1.6);
/// garbage audience token → named InvalidArgs.
#[test]
fn arc_query_list_pins_gm_vs_player_visibility_and_audience_grammar() {
    let tmp = TempStore::new("arc-vis");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.alpha", "Alpha");
    seed_arc(
        &rw,
        "arc.main.alpha",
        "active",
        &["char.npc.alpha"],
        &["char.npc.alpha"],
        &json!([]),
        None,
        None,
        "player",
    )
    .expect("create player arc");
    seed_arc(
        &rw,
        "arc.main.beta",
        "active",
        &["char.npc.alpha"],
        &["char.npc.alpha"],
        &json!([]),
        None,
        None,
        "gm",
    )
    .expect("create gm arc");

    // GM view (absent audience): every arc, ordered by arc_id.
    let gm = narrative::query("arc_query", &ro, &json!({})).expect("GM view");
    assert_eq!(ids_of(&gm), vec!["arc.main.alpha", "arc.main.beta"]);
    // The GM ceiling explicitly: same unfiltered face.
    let gm_explicit =
        narrative::query("arc_query", &ro, &json!({ "audience": "gm" })).expect("gm audience");
    assert_eq!(
        ids_of(&gm_explicit),
        vec!["arc.main.alpha", "arc.main.beta"]
    );
    // Player audience: the gm-tagged arc hides (the layer FILTERS).
    let player =
        narrative::query("arc_query", &ro, &json!({ "audience": "player" })).expect("player");
    assert_eq!(ids_of(&player), vec!["arc.main.alpha"]);

    // Garbage audience token → named InvalidArgs (never silent None).
    let err = named_err(narrative::query(
        "arc_query",
        &ro,
        &json!({ "audience": "nobody" }),
    ));
    match err {
        McpError::InvalidArgs { tool, message } => {
            assert_eq!(tool, "arc_query");
            assert_eq!(
                message,
                "'audience': unknown visibility 'nobody' (expected gm or player)"
            );
        }
        other => panic!("expected InvalidArgs, got {other:?}"),
    }
}

// --- 3. arc_query: get + status filter + not-found --------------------------------

/// `arc_query` get mode returns the full §5.1 record (ids as stable-id
/// text, linked events via their strict `to_json` shape — grammar-only
/// pass-through, 0008-D6); list mode's client-side `status` filter;
/// missing arc → named Query error (never null, D5).
#[test]
fn arc_query_get_status_filter_and_not_found_are_named() {
    let tmp = TempStore::new("arc-get");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.alpha", "Alpha");
    // A live chronicle record for the linked-event pass-through fixture.
    rec(&rw, "p-arc", 0, "beat.note", json!({ "note": "seed" }));
    seed_arc(
        &rw,
        "arc.main.alpha",
        "active",
        &["char.npc.alpha"],
        &["char.npc.alpha"],
        &json!([{ "kind": "chronicle", "pass_id": "p-arc", "step_seq": 0 }]),
        None,
        Some("chapter.main.one"),
        "player",
    )
    .expect("create active arc");
    seed_arc(
        &rw,
        "arc.main.beta",
        "resolved",
        &["char.npc.alpha"],
        &["char.npc.alpha"],
        &json!([]),
        None,
        None,
        "gm",
    )
    .expect("create resolved arc");

    // Get mode: every §5.1 field lands verbatim.
    let got =
        narrative::query("arc_query", &ro, &json!({ "id": "arc.main.alpha" })).expect("get arc");
    assert_eq!(got["id"], json!("arc.main.alpha"));
    assert_eq!(got["status"], json!("active"));
    assert_eq!(got["stakes"], json!(["char.npc.alpha"]));
    assert_eq!(got["participants"], json!(["char.npc.alpha"]));
    assert_eq!(
        got["linked_events"],
        json!([{"kind": "chronicle", "pass_id": "p-arc", "step_seq": 0}])
    );
    assert_eq!(got["chapter_ref"], json!("chapter.main.one"));
    assert_eq!(got["visibility"], json!("player"));

    // Status filter (client-side over the list): exact subset, per face.
    let active =
        narrative::query("arc_query", &ro, &json!({ "status": "active" })).expect("status filter");
    assert_eq!(ids_of(&active), vec!["arc.main.alpha"]);
    let resolved =
        narrative::query("arc_query", &ro, &json!({ "status": "resolved" })).expect("filter");
    assert_eq!(ids_of(&resolved), vec!["arc.main.beta"]);

    // Bad status token → named InvalidArgs.
    let err = named_err(narrative::query(
        "arc_query",
        &ro,
        &json!({ "status": "bogus" }),
    ));
    match err {
        McpError::InvalidArgs { tool, message } => {
            assert_eq!(tool, "arc_query");
            assert_eq!(message, "'status': unknown arc status 'bogus'");
        }
        other => panic!("expected InvalidArgs, got {other:?}"),
    }

    // Missing arc → named Query error carrying the raw id (never null).
    let err = named_err(narrative::query(
        "arc_query",
        &ro,
        &json!({ "id": "arc.main.missing" }),
    ));
    match err {
        McpError::Query { tool, message } => {
            assert_eq!(tool, "arc_query");
            assert_eq!(
                message,
                "arc arc.main.missing not found — discover valid ids with arc_query (omit 'id' for list mode, or search by name_fragment)"
            );
        }
        other => panic!("expected Query, got {other:?}"),
    }
}

// --- 4. id-arg grammar enforcement (D4) -------------------------------------------

/// Every id arg rides the §1.2 THREE-segment grammar: 2-seg and 4-seg
/// forms both refuse as named InvalidArgs (`{field}: {err}`); a
/// non-string id refuses as a type error.
#[test]
fn malformed_ids_refuse_as_invalid_args() {
    let tmp = TempStore::new("arc-ids");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    for bad in ["widget.x", "a.b.c.d"] {
        let err = named_err(narrative::query("arc_query", &ro, &json!({ "id": bad })));
        match err {
            McpError::InvalidArgs { tool, message } => {
                assert_eq!(tool, "arc_query");
                assert!(
                    message.starts_with("id: "),
                    "malformed id must name the field: {message}"
                );
            }
            other => panic!("expected InvalidArgs for {bad}, got {other:?}"),
        }
    }
    // Wrong-typed id → named type refusal.
    let err = named_err(narrative::query("arc_query", &ro, &json!({ "id": 42 })));
    match err {
        McpError::InvalidArgs { tool, message } => {
            assert_eq!(tool, "arc_query");
            assert_eq!(message, "'id' must be a string");
        }
        other => panic!("expected InvalidArgs, got {other:?}"),
    }
}

// --- 5. thread_query: derived clock + visibility (D8 test 5, AC2) ----------------

/// `thread_query` list mode augments every row with the DERIVED clock:
/// `filled` sums the increments HONESTLY (+1, +1, -1 → 1 — never
/// stored, 0008-D3), `size` mirrors the thread's clock, `segments`
/// carries every increment in PK order; the deadline face is null
/// without an injected `current_day`. Bad status token → named
/// InvalidArgs. Audience filters like arc_query (§1.6).
#[test]
fn thread_query_derives_clock_from_increments_and_filters_visibility() {
    let tmp = TempStore::new("thread-clock");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.alpha", "Alpha");
    let objective = json!([{ "kind": "pred", "id": "pred.state.alpha" }]);
    seed_thread(
        &rw,
        "thread.main.clock",
        "open",
        &objective,
        "char.npc.alpha",
        &["char.npc.alpha"],
        4,
        None,
        None,
        None,
        None,
        "player",
    )
    .expect("create clock thread");
    seed_thread(
        &rw,
        "thread.main.hidden",
        "open",
        &objective,
        "char.npc.alpha",
        &["char.npc.alpha"],
        2,
        None,
        None,
        None,
        None,
        "gm",
    )
    .expect("create gm thread");
    // Three progress increments as stored chronicle rows (the original
    // rode the REAL append boundary; the boundary only validates and
    // writes the same rows): +1, +1, then a COMPENSATING -1
    // (0008-D3: honest sum, no clamp).
    for (step, seg) in [(0usize, 1i64), (1, 1), (2, -1)] {
        rec(
            &rw,
            "p-clock",
            step,
            "thread.progress",
            json!({
                "thread": "thread.main.clock",
                "segments": seg,
                "evidence": format!("p-clock#{step}"),
            }),
        );
    }

    let gm = narrative::query("thread_query", &ro, &json!({})).expect("GM view");
    assert_eq!(ids_of(&gm), vec!["thread.main.clock", "thread.main.hidden"]);
    let row = &gm[0];
    assert_eq!(row["clock"]["size"], json!(4), "size mirrors clock_size");
    assert_eq!(row["clock"]["filled"], json!(1), "+1 +1 -1 == 1, derived");
    let segments = row["clock"]["segments"].as_array().expect("segments");
    assert_eq!(segments.len(), 3, "every increment is a segment");
    assert_eq!(segments[0]["pass_id"], json!("p-clock"));
    assert_eq!(segments[0]["step_seq"], json!(0));
    assert_eq!(segments[0]["segments"], json!(1));
    assert_eq!(segments[2]["segments"], json!(-1), "honest negative sum");
    assert!(
        row["deadline_status"].is_null(),
        "no injected current_day → null deadline face (R3)"
    );

    // Player audience hides the gm-tagged thread.
    let player = narrative::query("thread_query", &ro, &json!({ "audience": "player" }))
        .expect("player view");
    assert_eq!(ids_of(&player), vec!["thread.main.clock"]);

    // Bad status token → named InvalidArgs.
    let err = named_err(narrative::query(
        "thread_query",
        &ro,
        &json!({ "status": "bogus" }),
    ));
    match err {
        McpError::InvalidArgs { tool, message } => {
            assert_eq!(tool, "thread_query");
            assert_eq!(message, "'status': unknown thread status 'bogus'");
        }
        other => panic!("expected InvalidArgs, got {other:?}"),
    }
}

// --- 6. thread_query: deadline face vs INJECTED current_day (D8 test 6) -----------

/// The deadline face is computed against the INJECTED `current_day`
/// only — no wall clock anywhere (AC2). Literal days: deadline day 10;
/// day 9/10 → `on_track` (the deadline day itself is on track); day 11
/// → `overdue` (strictly past).
#[test]
fn thread_query_deadline_face_uses_the_injected_day_only() {
    let tmp = TempStore::new("thread-deadline");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.alpha", "Alpha");
    let objective = json!([{ "kind": "pred", "id": "pred.state.alpha" }]);
    // The original's `ThreadDeadline::Scheduled { day: 10, ..None }`
    // stores as: deadline_event NULL, scheduled_day 10, window cols
    // NULL (threads/dal.rs `create_thread`'s Scheduled arm).
    seed_thread(
        &rw,
        "thread.main.sched",
        "open",
        &objective,
        "char.npc.alpha",
        &["char.npc.alpha"],
        2,
        None,
        Some(10),
        None,
        None,
        "player",
    )
    .expect("create deadline thread");

    let before = narrative::query(
        "thread_query",
        &ro,
        &json!({ "id": "thread.main.sched", "current_day": 9 }),
    )
    .expect("before deadline");
    assert_eq!(before["deadline_status"], json!("on_track"));
    assert_eq!(
        before["deadline"],
        json!({"kind": "scheduled", "day": 10, "window_start": null, "window_end": null}),
        "the deadline lands as data (§3.6 scheduling shape)"
    );

    let at = narrative::query(
        "thread_query",
        &ro,
        &json!({ "id": "thread.main.sched", "current_day": 10 }),
    )
    .expect("on the deadline day");
    assert_eq!(at["deadline_status"], json!("on_track"));

    let after = narrative::query(
        "thread_query",
        &ro,
        &json!({ "id": "thread.main.sched", "current_day": 11 }),
    )
    .expect("after deadline");
    assert_eq!(after["deadline_status"], json!("overdue"));
}

// --- 7. thread_query: deadline face null without injection (D8 test 7) -------------

/// No `current_day` → null deadline face EVEN when a deadline exists;
/// a deadline-less thread stays null with injection too (DAL `None` →
/// null, never a fabricated face); wrong-typed `current_day` → named
/// InvalidArgs (no implicit coercion, no clock).
#[test]
fn thread_query_deadline_face_is_null_without_injection() {
    let tmp = TempStore::new("thread-null");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.alpha", "Alpha");
    let objective = json!([{ "kind": "pred", "id": "pred.state.alpha" }]);
    seed_thread(
        &rw,
        "thread.main.sched",
        "open",
        &objective,
        "char.npc.alpha",
        &["char.npc.alpha"],
        2,
        None,
        Some(10),
        None,
        None,
        "player",
    )
    .expect("create deadline thread");
    seed_thread(
        &rw,
        "thread.main.nodeadline",
        "open",
        &objective,
        "char.npc.alpha",
        &["char.npc.alpha"],
        2,
        None,
        None,
        None,
        None,
        "player",
    )
    .expect("create deadline-less thread");

    let no_day = narrative::query("thread_query", &ro, &json!({ "id": "thread.main.sched" }))
        .expect("no current_day");
    assert!(
        no_day["deadline_status"].is_null(),
        "deadline exists but no injected day → null face"
    );
    assert!(
        no_day["clock"]["filled"].is_number(),
        "clock face still present"
    );

    let deadlined_less = narrative::query(
        "thread_query",
        &ro,
        &json!({ "id": "thread.main.nodeadline", "current_day": 5 }),
    )
    .expect("deadline-less with day");
    assert!(
        deadlined_less["deadline_status"].is_null(),
        "deadline-less thread → null face even with injection"
    );

    for bad in [json!("five"), json!(1.5)] {
        let err = named_err(narrative::query(
            "thread_query",
            &ro,
            &json!({ "current_day": bad }),
        ));
        match err {
            McpError::InvalidArgs { tool, message } => {
                assert_eq!(tool, "thread_query");
                assert_eq!(message, "'current_day' must be an integer");
            }
            other => panic!("expected InvalidArgs for {bad}, got {other:?}"),
        }
    }
}

// --- 8. thread_query: get mode + unknown id (D8 test 8) ---------------------------

/// Get mode returns ONE thread with its clock (+ deadline when a day
/// is injected); an unknown id → named Query error (never null, D5).
#[test]
fn thread_query_get_mode_and_unknown_id_are_named() {
    let tmp = TempStore::new("thread-get");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.alpha", "Alpha");
    let objective = json!([{ "kind": "pred", "id": "pred.state.alpha" }]);
    seed_thread(
        &rw,
        "thread.main.x",
        "open",
        &objective,
        "char.npc.alpha",
        &["char.npc.alpha"],
        3,
        None,
        None,
        None,
        None,
        "player",
    )
    .expect("create thread");

    let got = narrative::query("thread_query", &ro, &json!({ "id": "thread.main.x" }))
        .expect("get thread");
    assert_eq!(got["id"], json!("thread.main.x"));
    assert_eq!(got["status"], json!("open"));
    assert_eq!(got["clock_size"], json!(3));
    assert_eq!(got["giver"], json!("char.npc.alpha"));
    assert_eq!(got["clock"]["size"], json!(3));
    assert_eq!(got["clock"]["filled"], json!(0), "no increments yet");
    assert!(got["deadline_status"].is_null());

    let err = named_err(narrative::query(
        "thread_query",
        &ro,
        &json!({ "id": "thread.main.missing" }),
    ));
    match err {
        McpError::Query { tool, message } => {
            assert_eq!(tool, "thread_query");
            assert_eq!(
                message,
                "thread thread.main.missing not found — discover valid ids with thread_query (omit 'id' for list mode, or search by name_fragment)"
            );
        }
        other => panic!("expected Query, got {other:?}"),
    }
}

// --- 9. belief_query: holder mode + BadHolder refusal (D8 tests 9-11) --------------

/// `belief_query` holder mode resolves over belief RECORDS (T3 D5 — no
/// edge cross-read; no edge rows exist here at all); audience filters
/// (§1.6); a non-char/org holder → the DAL's NAMED BadHolder refusal
/// surfaced as a Query error; a malformed holder id refuses at the
/// §1.2 grammar BEFORE the DAL (D4).
#[test]
fn belief_query_holder_mode_and_bad_holder_refusal() {
    let tmp = TempStore::new("belief-holder");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.alpha", "Alpha");
    seed_org(&rw, "org.faction.alpha", "Alpha faction");
    let subject_char = json!({ "kind": "char", "id": "char.npc.alpha" });
    seed_belief(
        &rw,
        "belief.knowledge.b1",
        &subject_char,
        "char.npc.alpha",
        "held",
        None,
        "player",
    )
    .expect("create belief b1");
    seed_belief(
        &rw,
        "belief.knowledge.b2",
        &subject_char,
        "org.faction.alpha",
        "disbelieved",
        None,
        "player",
    )
    .expect("create belief b2");
    seed_belief(
        &rw,
        "belief.knowledge.b3",
        &subject_char,
        "char.npc.alpha",
        "uncertain",
        None,
        "gm",
    )
    .expect("create gm belief b3");

    // GM view: every belief of the holder, ordered by belief_id.
    let gm = narrative::query("belief_query", &ro, &json!({ "holder": "char.npc.alpha" }))
        .expect("holder GM view");
    assert_eq!(
        ids_of(&gm),
        vec!["belief.knowledge.b1", "belief.knowledge.b3"]
    );
    // Player audience hides the gm-tagged belief.
    let player = narrative::query(
        "belief_query",
        &ro,
        &json!({ "holder": "char.npc.alpha", "audience": "player" }),
    )
    .expect("holder player view");
    assert_eq!(ids_of(&player), vec!["belief.knowledge.b1"]);
    // The org holder sees its own record (holder gate: char | org).
    let org_view = narrative::query(
        "belief_query",
        &ro,
        &json!({ "holder": "org.faction.alpha" }),
    )
    .expect("org holder view");
    assert_eq!(ids_of(&org_view), vec!["belief.knowledge.b2"]);

    // Non-char/org holder → named BadHolder refusal (DAL gate verbatim).
    let err = named_err(narrative::query(
        "belief_query",
        &ro,
        &json!({ "holder": "arc.main.alpha" }),
    ));
    match err {
        McpError::Query { tool, message } => {
            assert_eq!(tool, "belief_query");
            assert_eq!(
                message,
                "belief holder `arc.main.alpha`: must be a `char.*` or `org.*` id"
            );
        }
        other => panic!("expected Query (BadHolder), got {other:?}"),
    }

    // Malformed holder id → named InvalidArgs at the grammar seam (D4).
    let err = named_err(narrative::query(
        "belief_query",
        &ro,
        &json!({ "holder": "widget.x" }),
    ));
    match err {
        McpError::InvalidArgs { tool, message } => {
            assert_eq!(tool, "belief_query");
            assert!(message.starts_with("holder: "), "{message}");
        }
        other => panic!("expected InvalidArgs, got {other:?}"),
    }
}

// --- 10. belief_query: subject + stance filters + combination ---------------------

/// `belief_query` subject mode (strict `kind`-tagged JSON subject) and
/// client-side stance filter; holder AND subject combine (the subject
/// filter applies client-side over the holder rows — holder precedence
/// when both are given, orchestrator-accepted T6a deviation 3); bad
/// tokens → named InvalidArgs.
#[test]
fn belief_query_subject_stance_filters_and_combination() {
    let tmp = TempStore::new("belief-subject");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.alpha", "Alpha");
    seed_org(&rw, "org.faction.alpha", "Alpha faction");
    let subject_char = json!({ "kind": "char", "id": "char.npc.alpha" });
    seed_belief(
        &rw,
        "belief.knowledge.b1",
        &subject_char,
        "char.npc.alpha",
        "held",
        None,
        "player",
    )
    .expect("create belief b1");
    seed_belief(
        &rw,
        "belief.knowledge.b2",
        &subject_char,
        "char.npc.alpha",
        "disbelieved",
        None,
        "player",
    )
    .expect("create belief b2");
    let subject_org = json!({ "kind": "org", "id": "org.faction.alpha" });
    seed_belief(
        &rw,
        "belief.knowledge.b3",
        &subject_org,
        "org.faction.alpha",
        "held",
        None,
        "player",
    )
    .expect("create belief b3");

    let about = narrative::query(
        "belief_query",
        &ro,
        &json!({ "subject": subject_char.clone() }),
    )
    .expect("subject filter");
    assert_eq!(
        ids_of(&about),
        vec!["belief.knowledge.b1", "belief.knowledge.b2"]
    );

    // Stance filter (client-side, closed set).
    let held = narrative::query(
        "belief_query",
        &ro,
        &json!({ "subject": subject_char.clone(), "stance": "held" }),
    )
    .expect("stance filter");
    assert_eq!(ids_of(&held), vec!["belief.knowledge.b1"]);
    let disbelieved = narrative::query(
        "belief_query",
        &ro,
        &json!({ "subject": subject_char, "stance": "disbelieved" }),
    )
    .expect("stance filter");
    assert_eq!(ids_of(&disbelieved), vec!["belief.knowledge.b2"]);

    // Bad stance token → named InvalidArgs.
    let err = named_err(narrative::query(
        "belief_query",
        &ro,
        &json!({ "stance": "bogus" }),
    ));
    match err {
        McpError::InvalidArgs { tool, message } => {
            assert_eq!(tool, "belief_query");
            assert_eq!(message, "'stance': unknown stance 'bogus'");
        }
        other => panic!("expected InvalidArgs, got {other:?}"),
    }

    // Unknown subject kind → named InvalidArgs (strict from_json).
    let err = named_err(narrative::query(
        "belief_query",
        &ro,
        &json!({ "subject": { "kind": "bogus", "id": "char.npc.alpha" } }),
    ));
    match err {
        McpError::InvalidArgs { tool, message } => {
            assert_eq!(tool, "belief_query");
            assert_eq!(message, "subject: unknown belief subject kind `bogus`");
        }
        other => panic!("expected InvalidArgs, got {other:?}"),
    }

    // Combination: holder AND subject → the subject filter applies
    // client-side over the holder rows (intersection, T6a deviation 3).
    let combo = narrative::query(
        "belief_query",
        &ro,
        &json!({ "holder": "char.npc.alpha", "subject": subject_char }),
    )
    .expect("combined filter");
    assert_eq!(
        ids_of(&combo),
        vec!["belief.knowledge.b1", "belief.knowledge.b2"],
        "holder rows narrowed by the subject filter"
    );
    // Holder precedence: the org's rows narrowed by a char subject →
    // empty (a subject-wins implementation would return b1/b2 instead).
    let combo2 = narrative::query(
        "belief_query",
        &ro,
        &json!({ "holder": "org.faction.alpha", "subject": { "kind": "char", "id": "char.npc.alpha" } }),
    )
    .expect("combined filter 2");
    assert_eq!(
        ids_of(&combo2),
        Vec::<String>::new(),
        "holder branch wins; subject filter then empties it"
    );
}

// --- 11. belief_query: get + evidence face + bare list (D8 tests 9-11) -------------

/// Get mode adds the evidence history (`evidence_for_belief` — cited
/// `(pass_id, step_seq)` pairs in `(seq)` order with per-row
/// provenance); list rows carry their evidence too; the BARE list
/// (no id/holder/subject) rides `list_beliefs` (orchestrator-accepted
/// T6a deviation 2); a missing belief → named Query error (never null).
#[test]
fn belief_query_get_carries_evidence_and_bare_list_works() {
    let tmp = TempStore::new("belief-evidence");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.alpha", "Alpha");
    let subject_char = json!({ "kind": "char", "id": "char.npc.alpha" });
    seed_belief(
        &rw,
        "belief.knowledge.b1",
        &subject_char,
        "char.npc.alpha",
        "held",
        None,
        "player",
    )
    .expect("create belief b1");
    seed_belief(
        &rw,
        "belief.knowledge.b2",
        &subject_char,
        "char.npc.alpha",
        "held",
        None,
        "player",
    )
    .expect("create belief b2");
    // Evidence rides the stored rows (the original rode the REAL
    // boundaries: a chronicle record, then a citation link — the link
    // helper mirrors `append_belief_evidence`'s insert + seq mint).
    rec(&rw, "p-ev", 0, "beat.note", json!({ "note": "evidence" }));
    seed_belief_evidence(&rw, "belief.knowledge.b1", "p-ev", 0, "simulated")
        .expect("append belief evidence");

    let got = narrative::query("belief_query", &ro, &json!({ "id": "belief.knowledge.b1" }))
        .expect("get belief");
    assert_eq!(got["id"], json!("belief.knowledge.b1"));
    assert_eq!(
        got["subject"],
        json!({ "kind": "char", "id": "char.npc.alpha" })
    );
    assert_eq!(got["holder"], json!("char.npc.alpha"));
    assert_eq!(got["stance"], json!("held"));
    assert_eq!(got["visibility"], json!("player"));
    let evidence = got["evidence"].as_array().expect("evidence array");
    assert_eq!(evidence.len(), 1, "the one citation lands");
    assert_eq!(evidence[0]["pass_id"], json!("p-ev"));
    assert_eq!(evidence[0]["step_seq"], json!(0));
    assert_eq!(evidence[0]["provenance"], json!("simulated"));
    assert!(
        evidence[0]["seq"].is_i64(),
        "evidence carries its (seq) order"
    );

    // A belief WITHOUT evidence: empty array, never absent/null.
    let bare = narrative::query("belief_query", &ro, &json!({ "id": "belief.knowledge.b2" }))
        .expect("get belief b2");
    assert_eq!(bare["evidence"], json!([]));

    // List rows carry evidence too (the holder read fills it).
    let listed = narrative::query("belief_query", &ro, &json!({ "holder": "char.npc.alpha" }))
        .expect("holder list");
    assert_eq!(listed[0]["evidence"].as_array().expect("ev").len(), 1);

    // BARE list (deviation 2): no id/holder/subject → list_beliefs.
    let all = narrative::query("belief_query", &ro, &json!({})).expect("bare list");
    assert_eq!(
        ids_of(&all),
        vec!["belief.knowledge.b1", "belief.knowledge.b2"]
    );

    // Missing belief → named Query error (never null, D5).
    let err = named_err(narrative::query(
        "belief_query",
        &ro,
        &json!({ "id": "belief.knowledge.missing" }),
    ));
    match err {
        McpError::Query { tool, message } => {
            assert_eq!(tool, "belief_query");
            assert_eq!(
                message,
                "belief belief.knowledge.missing not found — discover valid ids with belief_query (omit id for list mode)"
            );
        }
        other => panic!("expected Query, got {other:?}"),
    }
}

// --- 12. rep_query: faction mode + standing projection (D8 tests 12-13) -----------

/// `rep_query` faction mode returns every holder's rep toward one
/// faction, each carrying its DERIVED standing: the honest unclamped
/// sum over the `rep.standing` chronicle log (+5, -2 → 3; never stored,
/// 0008-D3/AC2) plus the per-delta `standing_segments`. Audience
/// filters (§1.6); a rep with no deltas stands at 0 with no segments.
#[test]
fn rep_query_faction_mode_projects_derived_standing() {
    let tmp = TempStore::new("rep-faction");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.holder", "Holder one");
    seed_char(&rw, "char.npc.other", "Holder two");
    seed_org(&rw, "org.faction.alpha", "Alpha faction");
    // Evidence record the standing deltas cite (chronicle_live gate).
    rec(&rw, "p-rep", 0, "beat.note", json!({ "note": "delta" }));
    seed_rep(
        &rw,
        "rep.fame.a",
        "char.npc.holder",
        "org.faction.alpha",
        "player",
    )
    .expect("create rep a");
    seed_rep(
        &rw,
        "rep.fame.b",
        "char.npc.other",
        "org.faction.alpha",
        "gm",
    )
    .expect("create rep b");
    // Two rep.standing deltas as stored chronicle rows (the original
    // rode the SAME real boundary; it only validates and writes rows).
    for (step, delta) in [(1usize, 5i64), (2, -2)] {
        rec(
            &rw,
            "p-rep",
            step,
            "rep.standing",
            json!({
                "rep": "rep.fame.a",
                "delta": delta,
                "evidence": { "pass_id": "p-rep", "step_seq": 0 },
                "provenance": "observed",
            }),
        );
    }

    // GM view: both reps, ordered by rep_id; derived standing faces.
    let gm = narrative::query("rep_query", &ro, &json!({ "faction": "org.faction.alpha" }))
        .expect("faction GM view");
    assert_eq!(ids_of(&gm), vec!["rep.fame.a", "rep.fame.b"]);
    assert_eq!(
        gm[0]["standing"],
        json!(3),
        "+5 -2 == 3, derived from the log"
    );
    let segments = gm[0]["standing_segments"].as_array().expect("segments");
    assert_eq!(segments.len(), 2, "every delta is a segment");
    assert_eq!(segments[0]["pass_id"], json!("p-rep"));
    assert_eq!(segments[0]["step_seq"], json!(1));
    assert_eq!(segments[0]["delta"], json!(5));
    assert_eq!(segments[1]["delta"], json!(-2));
    assert_eq!(gm[1]["standing"], json!(0), "no deltas → zero standing");
    assert_eq!(gm[1]["standing_segments"], json!([]));

    // Player audience hides the gm-tagged rep (R2: both faces pinned).
    let player = narrative::query(
        "rep_query",
        &ro,
        &json!({ "faction": "org.faction.alpha", "audience": "player" }),
    )
    .expect("faction player view");
    assert_eq!(ids_of(&player), vec!["rep.fame.a"]);
}

// --- 13. rep_query: holder mode, get mode, retired refusal ------------------------

/// `rep_query` holder mode (one holder's reps toward every faction)
/// and get mode (one rep + its standing projection); a retired rep is
/// a NAMED error (never a panic, R5); an unknown rep → named Query
/// error (never null, D5).
#[test]
fn rep_query_holder_and_get_modes_and_retired_refusal() {
    let tmp = TempStore::new("rep-holder");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.holder", "Holder one");
    seed_char(&rw, "char.npc.other", "Holder two");
    seed_org(&rw, "org.faction.alpha", "Alpha faction");
    seed_org(&rw, "org.faction.beta", "Beta faction");
    seed_rep(
        &rw,
        "rep.fame.a",
        "char.npc.holder",
        "org.faction.alpha",
        "player",
    )
    .expect("create rep a");
    seed_rep(
        &rw,
        "rep.fame.b",
        "char.npc.other",
        "org.faction.beta",
        "player",
    )
    .expect("create rep b");

    // Holder mode: every faction this holder holds rep toward.
    let by_holder = narrative::query("rep_query", &ro, &json!({ "holder": "char.npc.holder" }))
        .expect("holder view");
    assert_eq!(ids_of(&by_holder), vec!["rep.fame.a"]);
    assert_eq!(by_holder[0]["standing"], json!(0));
    assert!(by_holder[0]["standing_segments"].is_array());

    // Get mode: one rep + its standing projection face.
    let got = narrative::query("rep_query", &ro, &json!({ "id": "rep.fame.a" })).expect("get rep");
    assert_eq!(got["id"], json!("rep.fame.a"));
    assert_eq!(got["holder"], json!("char.npc.holder"));
    assert_eq!(got["faction"], json!("org.faction.alpha"));
    assert_eq!(got["visibility"], json!("player"));
    assert!(got["standing"].is_i64(), "standing projection present");

    // Retired rep → NAMED error: retire_rep deletes the row, so this
    // surface refuses it as a named Query "not found" carrying the raw
    // id (retired ≠ missing is DAL-internal; never a panic — R5).
    retire_rep(&rw, "rep.fame.b").expect("retire rep b");
    let err = named_err(narrative::query(
        "rep_query",
        &ro,
        &json!({ "id": "rep.fame.b" }),
    ));
    match err {
        McpError::Query { tool, message } => {
            assert_eq!(tool, "rep_query");
            assert!(
                message.contains("rep.fame.b"),
                "retired refusal must name the rep: {message}"
            );
        }
        other => panic!("expected named Query for retired rep, got {other:?}"),
    }

    // Unknown rep → named Query error (never null, D5).
    let err = named_err(narrative::query(
        "rep_query",
        &ro,
        &json!({ "id": "rep.fame.z" }),
    ));
    match err {
        McpError::Query { tool, message } => {
            assert_eq!(tool, "rep_query");
            assert_eq!(
                message,
                "rep rep.fame.z not found — discover related reps with rep_query by 'holder' or 'faction' (no bare list view)"
            );
        }
        other => panic!("expected Query, got {other:?}"),
    }
}

// --- 14. rep_query: required-scope refusal + holder precedence (deviations 1 & 3) --

/// §5.4 reads are SCOPED: no bare list view — absent id/holder/faction
/// is a named InvalidArgs naming the requirement (orchestrator-accepted
/// T6a deviation 1, tests 12-13 design). When combined, holder wins
/// over faction (deviation 3): the result is the holder's rows, not
/// the faction's.
#[test]
fn rep_query_requires_scope_and_holder_wins_over_faction() {
    let tmp = TempStore::new("rep-scope");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.holder", "Holder one");
    seed_char(&rw, "char.npc.other", "Holder two");
    seed_org(&rw, "org.faction.alpha", "Alpha faction");
    seed_org(&rw, "org.faction.beta", "Beta faction");
    seed_rep(
        &rw,
        "rep.fame.a",
        "char.npc.holder",
        "org.faction.alpha",
        "player",
    )
    .expect("create rep a");
    seed_rep(
        &rw,
        "rep.fame.b",
        "char.npc.other",
        "org.faction.beta",
        "player",
    )
    .expect("create rep b");

    // Bare call → named InvalidArgs with the exact requirement message.
    let err = named_err(narrative::query("rep_query", &ro, &json!({})));
    match err {
        McpError::InvalidArgs { tool, message } => {
            assert_eq!(tool, "rep_query");
            assert_eq!(
                message,
                "rep_query requires one of 'id', 'holder', or 'faction'"
            );
        }
        other => panic!("expected InvalidArgs, got {other:?}"),
    }

    // Holder precedence: holder h1 + faction f2 → h1's rows only. A
    // faction-wins implementation would return rep.fame.b instead.
    let combo = narrative::query(
        "rep_query",
        &ro,
        &json!({ "holder": "char.npc.holder", "faction": "org.faction.beta" }),
    )
    .expect("combined scope");
    assert_eq!(
        ids_of(&combo),
        vec!["rep.fame.a"],
        "holder wins over faction when both are given"
    );
}

// --- 15. dispatch hygiene (D8 test 14) ---------------------------------------------

/// The four W siblings are deferred to §9 (0008-D1): dispatching any
/// of them through `narrative::query` refuses as UnknownTool — the R
/// seam advertises and answers exactly its four R tools.
#[test]
fn dispatch_refuses_the_w_siblings_as_unknown_tool() {
    let tmp = TempStore::new("dispatch");
    let _rw = tmp.open_rw();
    let ro = tmp.open_ro();
    for w in [
        "arc_status_update",
        "thread_progress",
        "belief_disclose",
        "rep_adjust",
    ] {
        let err = named_err(narrative::query(w, &ro, &json!({})));
        match err {
            McpError::UnknownTool { name } => assert_eq!(name, w),
            other => panic!("expected UnknownTool for {w}, got {other:?}"),
        }
    }
}

// --- 16. name-fragment search (0015-T2) ------------------------------------------------

/// `arc_query` list mode: `name_fragment` narrows by case-insensitive
/// substring of the id SLUG (never the whole id — narrative tables
/// carry no name column; 0015-T2 §3/§6.4), composes with the `status`
/// filter (AND), and is IGNORED in get-by-id mode.
#[test]
fn arc_query_name_fragment_search() {
    let tmp = TempStore::new("arc-search");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_arc(
        &rw,
        "narrative.arc.smuggler-routes",
        "active",
        &[],
        &[],
        &json!([]),
        None,
        None,
        "player",
    )
    .expect("create smuggler arc");
    seed_arc(
        &rw,
        "narrative.arc.border-war",
        "proposed",
        &[],
        &[],
        &json!([]),
        None,
        None,
        "player",
    )
    .expect("create border-war arc");

    let search =
        |args: serde_json::Value| narrative::query("arc_query", &ro, &args).expect("search");

    // Slug substring match (single row).
    let out = search(json!({ "name_fragment": "smuggler" }));
    assert_eq!(ids_of(&out), vec!["narrative.arc.smuggler-routes"]);

    // Case-insensitive slug match.
    let out = search(json!({ "name_fragment": "WAR" }));
    assert_eq!(ids_of(&out), vec!["narrative.arc.border-war"]);

    // No match → empty array (never an error).
    assert_eq!(search(json!({ "name_fragment": "zzz" })), json!([]));

    // AND semantics: "er" matches BOTH slugs (smugglER, bordER);
    // combined with the status filter only the proposed one survives.
    let out = search(json!({ "name_fragment": "er", "status": "proposed" }));
    assert_eq!(ids_of(&out), vec!["narrative.arc.border-war"]);

    // Get-by-id mode: the fragment is IGNORED (the id branch returns
    // first — name_fragment is never parsed, §3).
    let out = search(json!({
        "id": "narrative.arc.smuggler-routes",
        "name_fragment": "zzz"
    }));
    assert_eq!(out["id"], json!("narrative.arc.smuggler-routes"));
}

/// `thread_query` list mode: same slug-substring contract as arc_query
/// (0015-T2 §6.4) — case-insensitive, AND-composable with `status`,
/// ignored in get-by-id mode.
#[test]
fn thread_query_name_fragment_search() {
    let tmp = TempStore::new("thread-search");
    let rw = tmp.open_rw();
    let ro = tmp.open_ro();
    seed_char(&rw, "char.npc.alpha", "Alpha");
    let objective = json!([]);
    seed_thread(
        &rw,
        "thread.main.smuggler-runs",
        "open",
        &objective,
        "char.npc.alpha",
        &[],
        2,
        None,
        None,
        None,
        None,
        "player",
    )
    .expect("create smuggler thread");
    seed_thread(
        &rw,
        "thread.main.border-patrol",
        "complete",
        &objective,
        "char.npc.alpha",
        &[],
        2,
        None,
        None,
        None,
        None,
        "player",
    )
    .expect("create border-patrol thread");

    let search =
        |args: serde_json::Value| narrative::query("thread_query", &ro, &args).expect("search");

    // Slug substring match (single row).
    let out = search(json!({ "name_fragment": "smuggler" }));
    assert_eq!(ids_of(&out), vec!["thread.main.smuggler-runs"]);

    // Case-insensitive slug match.
    let out = search(json!({ "name_fragment": "PATROL" }));
    assert_eq!(ids_of(&out), vec!["thread.main.border-patrol"]);

    // No match → empty array (never an error).
    assert_eq!(search(json!({ "name_fragment": "zzz" })), json!([]));

    // AND semantics: "r" matches BOTH slugs; combined with the status
    // filter only the open one survives.
    let out = search(json!({ "name_fragment": "r", "status": "open" }));
    assert_eq!(ids_of(&out), vec!["thread.main.smuggler-runs"]);

    // Get-by-id mode: the fragment is IGNORED.
    let out = search(json!({
        "id": "thread.main.smuggler-runs",
        "name_fragment": "zzz"
    }));
    assert_eq!(out["id"], json!("thread.main.smuggler-runs"));
}
