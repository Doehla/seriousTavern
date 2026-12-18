//! T6b integration suite (§8.3 "Narrative (§5.)" R-class MCP read
//! paths): `arc_query` / `thread_query` / `belief_query` / `rep_query`
//! over the T6a narrative seam — list/get/filtered modes, derived
//! thread clock + deadline faces (injected `current_day`, never a wall
//! clock), evidence faces on belief reads, standing projections on rep
//! reads, audience (§1.6) filtering, and NAMED refusal errors
//! throughout (D5/D8).
//!
//! Harness: mcp_edges.rs TempStore precedent; fixtures through the
//! real DALs (expressiveness_narrative.rs precedent); bare TempStore —
//! no create_story/pack content (0008-D7). Deterministic: literal
//! days, injected params, no clock/network/random.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use mcp_common::{McpError, narrative};
use serious_tavern::arcs::{ArcStatus, LinkedEventRef, create_arc};
use serious_tavern::beliefs::{BeliefStance, BeliefSubject, append_belief_evidence, create_belief};
use serious_tavern::calendar::Date;
use serious_tavern::characters::{Provenance as CharProvenance, create_character};
use serious_tavern::chronicle::{
    ChronicleRecord, Provenance as ChronicleProvenance, append as chronicle_append,
};
use serious_tavern::ids::EntityId;
use serious_tavern::orgs::{CohesionInputs, OrgStructure, Provenance as OrgProvenance, create_org};
use serious_tavern::reputation::{create_rep, retire_rep};
use serious_tavern::store::Store;
use serious_tavern::threads::{
    ObjectiveCondition, ThreadDeadline, ThreadStatus, append_thread_progress, create_thread,
};
use serious_tavern::visibility::Visibility;

// --- harness (mcp_edges.rs precedent) -------------------------------------------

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
            "st-mcp-narr-{}-{}-{}.doltlite",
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

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid narrative-suite id")
}

/// Seed one campaign character (holder/liveness fixture — mcp_edges
/// `seed_char` precedent).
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

/// Seed one live org (faction/holder liveness fixture —
/// expressiveness_narrative.rs `seed_org` precedent).
fn seed_org(store: &Store, raw: &str, label: &str) -> EntityId {
    let oid = id(raw);
    create_org(
        store,
        &oid,
        "faction",
        OrgProvenance::Campaign,
        None,
        label,
        "Fixture org.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs::default(),
        "stable",
    )
    .expect("seed org");
    oid
}

/// A grammar-valid chronicle record fixture (expressiveness `rec`
/// precedent): word-segment scope, literal day, typed
/// visibility/provenance.
fn rec(pass_id: &str, step_seq: usize, rtype: &str, payload: Value) -> ChronicleRecord {
    ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day: 1,
        scope: "town".to_string(),
        rtype: rtype.to_string(),
        payload,
        visibility: Visibility::Player,
        provenance: ChronicleProvenance::Simulated,
    }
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let stake = std::slice::from_ref(&npc);
    create_arc(
        &store,
        &id("arc.main.alpha"),
        &ArcStatus::Active,
        stake,
        stake,
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("create player arc");
    create_arc(
        &store,
        &id("arc.main.beta"),
        &ArcStatus::Active,
        stake,
        stake,
        &[],
        None,
        None,
        Visibility::Gm,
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    // A live chronicle record for the linked-event pass-through fixture.
    chronicle_append(
        &store,
        &rec("p-arc", 0, "beat.note", json!({ "note": "seed" })),
    )
    .expect("append chronicle record");
    create_arc(
        &store,
        &id("arc.main.alpha"),
        &ArcStatus::Active,
        std::slice::from_ref(&npc),
        std::slice::from_ref(&npc),
        &[LinkedEventRef::Chronicle {
            pass_id: "p-arc".to_string(),
            step_seq: 0,
        }],
        None,
        Some(&id("chapter.main.one")),
        Visibility::Player,
    )
    .expect("create active arc");
    create_arc(
        &store,
        &id("arc.main.beta"),
        &ArcStatus::Resolved,
        std::slice::from_ref(&npc),
        std::slice::from_ref(&npc),
        &[],
        None,
        None,
        Visibility::Gm,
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
            assert_eq!(message, "arc arc.main.missing not found");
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
    let _store = tmp.create();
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let objective = [ObjectiveCondition::Pred(id("pred.state.alpha"))];
    create_thread(
        &store,
        &id("thread.main.clock"),
        &ThreadStatus::Open,
        &objective,
        &npc,
        std::slice::from_ref(&npc),
        4,
        None,
        Visibility::Player,
    )
    .expect("create clock thread");
    create_thread(
        &store,
        &id("thread.main.hidden"),
        &ThreadStatus::Open,
        &objective,
        &npc,
        std::slice::from_ref(&npc),
        2,
        None,
        Visibility::Gm,
    )
    .expect("create gm thread");
    // Three progress increments through the REAL append boundary:
    // +1, +1, then a COMPENSATING -1 (0008-D3: honest sum, no clamp).
    for (step, seg) in [(0usize, 1i64), (1, 1), (2, -1)] {
        append_thread_progress(
            &store,
            &rec(
                "p-clock",
                step,
                "thread.progress",
                json!({
                    "thread": "thread.main.clock",
                    "segments": seg,
                    "evidence": format!("p-clock#{step}"),
                }),
            ),
        )
        .expect("append thread progress");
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let objective = [ObjectiveCondition::Pred(id("pred.state.alpha"))];
    create_thread(
        &store,
        &id("thread.main.sched"),
        &ThreadStatus::Open,
        &objective,
        &npc,
        std::slice::from_ref(&npc),
        2,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).expect("literal day"),
            window_start: None,
            window_end: None,
        }),
        Visibility::Player,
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let objective = [ObjectiveCondition::Pred(id("pred.state.alpha"))];
    create_thread(
        &store,
        &id("thread.main.sched"),
        &ThreadStatus::Open,
        &objective,
        &npc,
        std::slice::from_ref(&npc),
        2,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).expect("literal day"),
            window_start: None,
            window_end: None,
        }),
        Visibility::Player,
    )
    .expect("create deadline thread");
    create_thread(
        &store,
        &id("thread.main.nodeadline"),
        &ThreadStatus::Open,
        &objective,
        &npc,
        std::slice::from_ref(&npc),
        2,
        None,
        Visibility::Player,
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let objective = [ObjectiveCondition::Pred(id("pred.state.alpha"))];
    create_thread(
        &store,
        &id("thread.main.x"),
        &ThreadStatus::Open,
        &objective,
        &npc,
        std::slice::from_ref(&npc),
        3,
        None,
        Visibility::Player,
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
            assert_eq!(message, "thread thread.main.missing not found");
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let org = seed_org(&store, "org.faction.alpha", "Alpha faction");
    create_belief(
        &store,
        &id("belief.knowledge.b1"),
        &BeliefSubject::Char(npc.clone()),
        &npc,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief b1");
    create_belief(
        &store,
        &id("belief.knowledge.b2"),
        &BeliefSubject::Char(npc.clone()),
        &org,
        BeliefStance::Disbelieved,
        None,
        Visibility::Player,
    )
    .expect("create belief b2");
    create_belief(
        &store,
        &id("belief.knowledge.b3"),
        &BeliefSubject::Char(npc.clone()),
        &npc,
        BeliefStance::Uncertain,
        None,
        Visibility::Gm,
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let org = seed_org(&store, "org.faction.alpha", "Alpha faction");
    create_belief(
        &store,
        &id("belief.knowledge.b1"),
        &BeliefSubject::Char(npc.clone()),
        &npc,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief b1");
    create_belief(
        &store,
        &id("belief.knowledge.b2"),
        &BeliefSubject::Char(npc.clone()),
        &npc,
        BeliefStance::Disbelieved,
        None,
        Visibility::Player,
    )
    .expect("create belief b2");
    create_belief(
        &store,
        &id("belief.knowledge.b3"),
        &BeliefSubject::Org(org.clone()),
        &org,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief b3");

    let subject_char = json!({ "kind": "char", "id": "char.npc.alpha" });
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    create_belief(
        &store,
        &id("belief.knowledge.b1"),
        &BeliefSubject::Char(npc.clone()),
        &npc,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief b1");
    create_belief(
        &store,
        &id("belief.knowledge.b2"),
        &BeliefSubject::Char(npc.clone()),
        &npc,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief b2");
    // Evidence rides the REAL boundaries: a chronicle record, then a
    // citation link (expressiveness_narrative.rs precedent).
    chronicle_append(
        &store,
        &rec("p-ev", 0, "beat.note", json!({ "note": "evidence" })),
    )
    .expect("append evidence record");
    append_belief_evidence(
        &store,
        &id("belief.knowledge.b1"),
        "p-ev",
        0,
        ChronicleProvenance::Simulated,
    )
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
            assert_eq!(message, "belief belief.knowledge.missing not found");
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let h1 = seed_char(&store, "char.npc.holder", "Holder one");
    let h2 = seed_char(&store, "char.npc.other", "Holder two");
    let f1 = seed_org(&store, "org.faction.alpha", "Alpha faction");
    // Evidence record the standing deltas cite (chronicle_live gate).
    chronicle_append(
        &store,
        &rec("p-rep", 0, "beat.note", json!({ "note": "delta" })),
    )
    .expect("append evidence record");
    create_rep(&store, &id("rep.fame.a"), &h1, &f1, Visibility::Player).expect("create rep a");
    create_rep(&store, &id("rep.fame.b"), &h2, &f1, Visibility::Gm).expect("create rep b");
    // Two rep.standing deltas through the SAME real boundary (T5 R2).
    for (step, delta) in [(1usize, 5i64), (2, -2)] {
        chronicle_append(
            &store,
            &rec(
                "p-rep",
                step,
                "rep.standing",
                json!({
                    "rep": "rep.fame.a",
                    "delta": delta,
                    "evidence": { "pass_id": "p-rep", "step_seq": 0 },
                    "provenance": "observed",
                }),
            ),
        )
        .expect("append rep.standing delta");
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let h1 = seed_char(&store, "char.npc.holder", "Holder one");
    let h2 = seed_char(&store, "char.npc.other", "Holder two");
    let f1 = seed_org(&store, "org.faction.alpha", "Alpha faction");
    let f2 = seed_org(&store, "org.faction.beta", "Beta faction");
    create_rep(&store, &id("rep.fame.a"), &h1, &f1, Visibility::Player).expect("create rep a");
    create_rep(&store, &id("rep.fame.b"), &h2, &f2, Visibility::Player).expect("create rep b");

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
    retire_rep(&store, &id("rep.fame.b")).expect("retire rep b");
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
            assert_eq!(message, "rep rep.fame.z not found");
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
    let store = tmp.create();
    let ro = tmp.open_ro();
    let h1 = seed_char(&store, "char.npc.holder", "Holder one");
    let h2 = seed_char(&store, "char.npc.other", "Holder two");
    let f1 = seed_org(&store, "org.faction.alpha", "Alpha faction");
    let f2 = seed_org(&store, "org.faction.beta", "Beta faction");
    create_rep(&store, &id("rep.fame.a"), &h1, &f1, Visibility::Player).expect("create rep a");
    create_rep(&store, &id("rep.fame.b"), &h2, &f2, Visibility::Player).expect("create rep b");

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
    let _store = tmp.create();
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
