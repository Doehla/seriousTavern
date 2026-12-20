//! T4 scripted story pins for the story-driven integration tier
//! (task 0013, design D1–D3): the S1 (`story-cairnhold-gate`, rules
//! child, 2 turns) + S2 (`story-pass-crossing`, lore child, 1 turn)
//! story scripts over the T2 scaffold — hard pins on ARTIFACTS only
//! (tool trace, terminations, chronicle rows, recall, pass-id
//! derivation); narration content stays SOFT. Zero network, zero wall
//! clock, zero env dependence: the default gate runs every pin here.
//!
//! The lore_query gap is pinned AS CONTRACT (D3): the scripted AND
//! live traces hard-pin that `lore_query` is consulted and returns
//! EXACTLY the frozen not-implemented error. When the §1.6
//! visibility/audience wiring lands, the pin fails LOUDLY on purpose —
//! a visible, intentional re-pin (one line each), never a bug. The
//! deep-lore TRUTH is proven server-side against the story-run store
//! (T1's pin shape) in the S2 test.
//!
//! `fetched_entry_ids` is a LOCAL copy of story_loop.rs's private
//! parse (D5: deliberate duplication — T2's file stays closed).

mod story_driver;

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use serious_tavern::llm::FakeTransport;
use serious_tavern::memory::UnitKind;
use serious_tavern::pipeline::{WiredTurnReport, valid_pass_id};
use serious_tavern::store::Store;
use serious_tavern::visibility::Visibility;

use story_driver::{
    GmBudgets, GmRunReport, McpChild, TempParent, Termination, collect_turn_artifacts, entity_id,
    gm_loop, gm_narration_response, gm_tool_call_response, join_turn, materialize, openai_tools,
    pass_id_for, seed_story_world, story_journal, story_registry, story_store_path, summary_text,
    test_client, wired_responses,
};

/// The S1 deep-lore answer string (fixture verbatim): it exists ONLY
/// in the deep record's `truth` key — the surface body never contains
/// it (D3's server-side truth proof; story_pack.rs's const duplicated
/// per-binary).
const DEEP_TRUTH: &str = "The flooded mine shaft under Cairnhold reconnects to the pass road below the snowline; a guided wagon can cross underground.";

/// The frozen `lore_query` not-implemented error, caller-visible
/// VERBATIM (mcp/common's McpError Display = "MCP query {tool} failed:
/// {message}"; pinned in mcp/lore's e2e). CONTRACT PIN (D3, R-T4-2):
/// the §1.6 implementation intentionally breaks this pin — the re-pin
/// is one line each (scripted here + live in story_live.rs).
const LORE_QUERY_NOT_IMPLEMENTED: &str = "MCP query lore_query failed: not implemented until the §1.6 visibility/audience wiring lands (name-only catalog entry)";

// --- D1: the story scripts (const data) --------------------------------------

/// S1 story id (D1): kebab-case, passes `validate_story_name`; pass
/// ids derive as `story_cairnhold_gate_t{n}` (1-based) and pass
/// `valid_pass_id` — the two grammars stay distinct.
const S1_STORY_ID: &str = "story-cairnhold-gate";
/// S1 story label (materialization).
const S1_LABEL: &str = "story cairnhold gate";
/// S1 situation prompts (D1): name the SITUATION, never a tool — the
/// GM must choose from the live catalog.
const S1_PROMPTS: [&str; 2] = [
    "The wagon train rolls up to the Cairnhold gate at dusk; the gate-keeper wants to know whether the manifest may pass as written.",
    "The gate-keeper asks what the ledger says about the train's readiness.",
];

/// S2 story id (D1): kebab-case, passes `validate_story_name`; the
/// pass id derives as `story_pass_crossing_t1`.
const S2_STORY_ID: &str = "story-pass-crossing";
/// S2 story label (materialization).
const S2_LABEL: &str = "story pass crossing";
/// S2 situation prompt (D1): ONE turn, names the SITUATION, never a
/// tool.
const S2_PROMPT: &str = "A caravan master asks whether the old pass road can be crossed before spring; the gate-keeper consults what the town records truly know about the pass.";

/// Placeholder endpoint/model — [`FakeTransport`] ignores the URL; the
/// wire format still carries them (story_loop.rs precedent).
const FAKE_URL: &str = "http://story.test/v1/chat/completions";
const FAKE_MODEL: &str = "story-gm";

/// Generous run-total budgets (the exhaustion paths are pinned by
/// story_loop.rs, not here).
const GENEROUS: GmBudgets = GmBudgets {
    max_turns: 4,
    max_tool_calls: 8,
};

// --- the shared scripted runner (D1: ONE local runner fn) ---------------------

/// Collect every `entry_id` from a `rule_fetch_applicable` result
/// (modules[].entries[].entry_id) — LOCAL copy of story_loop.rs's
/// private parse (D5: deliberate duplication; T2's file stays closed).
fn fetched_entry_ids(result_verbatim: &str) -> Vec<String> {
    let parsed: Value =
        serde_json::from_str(result_verbatim).expect("rule_fetch_applicable result is JSON");
    parsed["modules"]
        .as_array()
        .expect("modules array")
        .iter()
        .flat_map(|module| module["entries"].as_array().expect("entries array"))
        .map(|entry| {
            entry["entry_id"]
                .as_str()
                .expect("entry_id string")
                .to_string()
        })
        .collect()
}

/// The shared scripted-story runner (D1): seed → spawn the domain
/// child AFTER the seeds commit (T2 ordering contract: the child opens
/// the store file once the seeded world is durable) → scripted FIFO →
/// `gm_loop` with the per-turn `join_turn` hook → teardown. Returns
/// the run report + the stashed (pass_id, wired report) pairs for the
/// per-story pins. The join is HARD here (deterministic: the stash
/// pattern's push happens only on Ok).
async fn run_scripted_story(
    parent: &TempParent,
    store: &Store,
    story_id: &str,
    domain: &str,
    script: &[String],
    queue: Vec<Value>,
) -> (GmRunReport, Vec<(String, WiredTurnReport)>) {
    seed_story_world(store);

    let mut child = McpChild::spawn(domain, &story_store_path(parent));
    let tools = openai_tools(&child.list_tools());

    let transport = Arc::new(FakeTransport::new(queue));
    let client = test_client(Arc::clone(&transport));
    let journal = story_journal(parent);
    let registry = story_registry();
    // Join-closure stash: each turn's (pass_id, wired report) for the
    // post-run pins (a plain Vec cannot be moved into per-call
    // futures).
    let stash: Arc<Mutex<Vec<(String, WiredTurnReport)>>> = Arc::new(Mutex::new(Vec::new()));

    let stash_for_loop = Arc::clone(&stash);
    let run = gm_loop(
        &*transport,
        FAKE_URL,
        FAKE_MODEL,
        &tools,
        GENEROUS,
        script,
        &mut child,
        |turn_idx, report| {
            let pass_id = pass_id_for(story_id, turn_idx + 1);
            let transcript = report.transcript.clone();
            let stash = Arc::clone(&stash_for_loop);
            // Capture discipline (T2 pattern): `store` is a Copy
            // `&Store` (moves as a copy — no E0382); the non-Copy
            // locals are captured by REFERENCE per call, so `async
            // move` only ever moves Copy references out of the FnMut
            // environment.
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                let wired = join_turn(
                    store,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                .map_err(|e| e.to_string())?;
                stash.lock().expect("join stash").push((pass_id, wired));
                Ok(())
            }
        },
    )
    .await;
    child.kill();

    let stashed = std::mem::take(&mut *stash.lock().expect("join stash"));
    (run, stashed)
}

// --- S1: story-cairnhold-gate (rules child, 2 turns) --------------------------

/// The S1 scripted pins (D1/D2): turn 1 = [`rule_fetch_applicable {}`
/// (entry-id containment for the pack's cargo-load procedure) →
/// `tracker_read` on the seeded gatekeeper (mcp/common's result shape,
/// source wins)], turn 2 = narration-only. Hard: tool trace values,
/// named terminations, EXACTLY 2 chronicle rows per pass with verbatim
/// summary content, pass-id derivation, turn-2 recall continuity.
/// Narration content is SOFT (D2-5).
#[tokio::test]
async fn s1_cairnhold_gate_pins_scripted_trace_and_join() {
    let (parent, created) = materialize(S1_STORY_ID, S1_LABEL);
    let store = created.store.clone();

    // S1 FIFO (D1): turn 1's two tool calls + narration, turn 1's
    // wired responses, turn 2's narration, turn 2's wired responses.
    // Ordering contract: the join hook completes turn N's wired turn
    // BEFORE turn N+1's GM loop starts; exhaustion would surface as
    // the named "fake transport exhausted" panic.
    let mut queue = vec![
        gm_tool_call_response("call_fetch", "rule_fetch_applicable", json!({})),
        gm_tool_call_response(
            "call_tracker",
            "tracker_read",
            json!({
                "character_id": "char.npc.gate-keeper",
                "tracker_id": "rule.tracker.readiness",
            }),
        ),
        gm_narration_response(&summary_text(1)),
    ];
    queue.extend(wired_responses(1));
    queue.push(gm_narration_response(&summary_text(2)));
    queue.extend(wired_responses(2));

    let script: Vec<String> = S1_PROMPTS.iter().map(|prompt| prompt.to_string()).collect();
    let (run, stashed) =
        run_scripted_story(&parent, &store, S1_STORY_ID, "rules", &script, queue).await;

    // Run-level pins (D2-2): one named termination; both script turns ran.
    assert_eq!(run.termination, Termination::SceneComplete);
    assert_eq!(run.turns.len(), 2, "both script turns ran");

    // D1/D2-6: pass-id derivation — kebab story id → snake pass ids,
    // both satisfying the product's `valid_pass_id` grammar.
    let pass1 = pass_id_for(S1_STORY_ID, 1);
    let pass2 = pass_id_for(S1_STORY_ID, 2);
    assert_eq!(pass1, "story_cairnhold_gate_t1");
    assert_eq!(pass2, "story_cairnhold_gate_t2");
    assert!(valid_pass_id(&pass1) && valid_pass_id(&pass2));

    // Turn 1: the pinned tool sequence (D2-1 hard pins).
    let turn1 = &run.turns[0];
    assert_eq!(turn1.termination, Termination::SceneComplete);
    assert!(turn1.degradations.is_empty(), "no degradations in S1");
    assert_eq!(turn1.tool_trace.len(), 2, "fetch then tracker read");

    // (a) rule_fetch_applicable {} ⇒ the pack's cargo-load rule.
    assert_eq!(turn1.tool_trace[0].tool, "rule_fetch_applicable");
    assert_eq!(turn1.tool_trace[0].arguments, json!({}));
    assert!(!turn1.tool_trace[0].is_error);
    let entry_ids = fetched_entry_ids(&turn1.tool_trace[0].result_verbatim);
    assert!(
        entry_ids.contains(&"rule.procedure.cargo-load".to_string()),
        "fetched rules include the pack procedure: {entry_ids:?}"
    );

    // (b) tracker_read ⇒ the SEEDED values verbatim (source wins:
    // mcp/common's result shape).
    assert_eq!(turn1.tool_trace[1].tool, "tracker_read");
    assert_eq!(
        turn1.tool_trace[1].arguments,
        json!({
            "character_id": "char.npc.gate-keeper",
            "tracker_id": "rule.tracker.readiness",
        })
    );
    assert!(!turn1.tool_trace[1].is_error);
    let tracker: Value =
        serde_json::from_str(&turn1.tool_trace[1].result_verbatim).expect("tracker result JSON");
    assert_eq!(tracker["character_id"], json!("char.npc.gate-keeper"));
    assert_eq!(tracker["tracker_id"], json!("rule.tracker.readiness"));
    assert_eq!(tracker["value"], json!(3), "seeded readiness is 3");
    assert_eq!(tracker["kind"], json!("npc"), "kind == the id kind segment");
    assert_eq!(
        tracker["label"],
        json!("Gate Keeper"),
        "verbatim character label"
    );

    // Narration is SOFT (D2-5): present, content not pinned.
    assert!(turn1.narration.is_some(), "turn 1 ends on narration");

    // Turn 2: straight to narration — no tool calls (the loop
    // tolerates zero-tool turns).
    let turn2 = &run.turns[1];
    assert_eq!(turn2.termination, Termination::SceneComplete);
    assert!(turn2.tool_trace.is_empty());
    assert!(turn2.degradations.is_empty());
    assert!(turn2.narration.is_some());

    // D2-7: the join ran once per turn, in order, with unique pass ids.
    assert_eq!(stashed.len(), 2);
    assert_eq!(stashed[0].0, pass1);
    assert_eq!(stashed[1].0, pass2);

    // Wired turn 1: verbatim summary; recall EMPTY (no embeddings
    // existed when turn 1's recall phase ran — D2-4).
    let wired1 = &stashed[0].1;
    assert_eq!(wired1.turn.summary, summary_text(1), "summary verbatim");
    assert!(
        wired1.recall_items.is_empty(),
        "turn-1 recall is empty: {:?}",
        wired1.recall_items
    );

    // Wired turn 2: recall continuity — turn 1's promoted summary
    // surfaces through the embedding write (D2-4).
    let wired2 = &stashed[1].1;
    assert_eq!(wired2.turn.summary, summary_text(2), "summary verbatim");
    assert!(
        wired2
            .recall_items
            .iter()
            .any(|item| item.unit_kind == UnitKind::Summary
                && item.id == "story_cairnhold_gate_t1#0"),
        "turn-2 recall surfaces turn-1's summary: {:?}",
        wired2.recall_items
    );

    // D2-3 chronicle artifacts: EXACTLY 2 rows per pass; the summary
    // row pins the verbatim text, the tracker row pins the
    // schema-checked tracker fields (whole-payload equality would
    // over-pin the SceneTracker round-trip — T2 precedent).
    let artifacts1 = collect_turn_artifacts(&store, &pass1, turn1, wired1).expect("artifacts t1");
    assert_eq!(
        artifacts1.chronicle_rows.len(),
        2,
        "summary + tracker rows only"
    );
    let summary_row = artifacts1
        .chronicle_rows
        .iter()
        .find(|row| row.step_seq == 0)
        .expect("summary row");
    assert_eq!(summary_row.rtype, "summary");
    assert_eq!(
        summary_row.payload["summary"],
        json!(summary_text(1)),
        "summary content verbatim"
    );
    let tracker_row = artifacts1
        .chronicle_rows
        .iter()
        .find(|row| row.step_seq == 1)
        .expect("tracker row");
    assert_eq!(tracker_row.rtype, "scene_tracker");
    assert_eq!(
        tracker_row.payload["time"],
        json!("dusk"),
        "tracker verbatim"
    );
    assert_eq!(
        tracker_row.payload["location"],
        json!("the gate"),
        "tracker verbatim"
    );

    let artifacts2 = collect_turn_artifacts(&store, &pass2, turn2, wired2).expect("artifacts t2");
    assert_eq!(
        artifacts2.chronicle_rows.len(),
        2,
        "summary + tracker rows only"
    );
    let summary_row2 = artifacts2
        .chronicle_rows
        .iter()
        .find(|row| row.step_seq == 0)
        .expect("summary row");
    assert_eq!(
        summary_row2.payload["summary"],
        json!(summary_text(2)),
        "summary content verbatim"
    );
    // The collector pairs the wired turn's recall (turn 2 carries the
    // promoted-summary pin through the artifact surface too).
    assert!(
        artifacts2
            .recall_items
            .iter()
            .any(|item| item.unit_kind == UnitKind::Summary
                && item.id == "story_cairnhold_gate_t1#0"),
        "artifact recall carries the D4 pin: {:?}",
        artifacts2.recall_items
    );
}

// --- S2: story-pass-crossing (lore child, 1 turn) -----------------------------

/// The S2 scripted pins (D1/D2/D3): the single scripted GM turn
/// consults the catalog-known `lore_query` (empty-object schema),
/// which answers the frozen not-implemented error as an `is_error`
/// result — recorded in the trace, the loop CONTINUES (no Degradation
/// for catalog-known tools). Hard: the trace carries `lore_query` with
/// the frozen error VERBATIM (CONTRACT pin — the §1.6 implementation
/// intentionally breaks it; re-pin is one line), named terminations,
/// EXACTLY 2 chronicle rows, empty single-turn recall, pass-id
/// derivation. PLUS the server-side lore truth proof (D3): the deep
/// record's `truth` == [`DEEP_TRUTH`], visibility `Gm`; the surface
/// record carries `summary` but NO `truth`; the visibility lists
/// separate the two.
#[tokio::test]
async fn s2_pass_crossing_pins_frozen_lore_error() {
    let (parent, created) = materialize(S2_STORY_ID, S2_LABEL);
    let store = created.store.clone();

    // S2 FIFO (D1): the lore consultation + narration, then the wired
    // responses.
    let mut queue = vec![
        gm_tool_call_response("call_lore", "lore_query", json!({})),
        gm_narration_response(&summary_text(1)),
    ];
    queue.extend(wired_responses(1));

    let script = vec![S2_PROMPT.to_string()];
    let (run, stashed) =
        run_scripted_story(&parent, &store, S2_STORY_ID, "lore", &script, queue).await;

    // Run-level pins (D2-2).
    assert_eq!(run.termination, Termination::SceneComplete);
    assert_eq!(run.turns.len(), 1, "the one script turn ran");

    // D1/D2-6: pass-id derivation.
    let pass1 = pass_id_for(S2_STORY_ID, 1);
    assert_eq!(pass1, "story_pass_crossing_t1");
    assert!(valid_pass_id(&pass1));

    let turn = &run.turns[0];
    assert_eq!(turn.termination, Termination::SceneComplete);
    assert!(
        turn.degradations.is_empty(),
        "a catalog tool's is_error is NOT a degradation"
    );
    assert_eq!(turn.tool_trace.len(), 1, "the single lore consultation");

    // The CONTRACT pin (D3): `lore_query` consulted, answered with
    // the frozen not-implemented error VERBATIM.
    assert_eq!(turn.tool_trace[0].tool, "lore_query");
    assert_eq!(turn.tool_trace[0].arguments, json!({}));
    assert!(turn.tool_trace[0].is_error, "the gap answers is_error");
    assert_eq!(
        turn.tool_trace[0].result_verbatim, LORE_QUERY_NOT_IMPLEMENTED,
        "the frozen not-implemented string VERBATIM (contract pin, D3)"
    );

    // Narration is SOFT (D2-5): present, content not pinned.
    assert!(turn.narration.is_some(), "the turn ends on narration");

    // D2-7: the join ran once, with the derived pass id.
    assert_eq!(stashed.len(), 1);
    assert_eq!(stashed[0].0, pass1);

    // Wired turn 1: verbatim summary; recall EMPTY (single turn —
    // no prior summary exists, D2-4).
    let wired1 = &stashed[0].1;
    assert_eq!(wired1.turn.summary, summary_text(1), "summary verbatim");
    assert!(
        wired1.recall_items.is_empty(),
        "single-turn recall is empty: {:?}",
        wired1.recall_items
    );

    // D2-3 chronicle artifacts: EXACTLY 2 rows for the one pass.
    let artifacts = collect_turn_artifacts(&store, &pass1, turn, wired1).expect("artifacts t1");
    assert_eq!(
        artifacts.chronicle_rows.len(),
        2,
        "summary + tracker rows only"
    );
    let summary_row = artifacts
        .chronicle_rows
        .iter()
        .find(|row| row.step_seq == 0)
        .expect("summary row");
    assert_eq!(summary_row.rtype, "summary");
    assert_eq!(
        summary_row.payload["summary"],
        json!(summary_text(1)),
        "summary content verbatim"
    );
    let tracker_row = artifacts
        .chronicle_rows
        .iter()
        .find(|row| row.step_seq == 1)
        .expect("tracker row");
    assert_eq!(tracker_row.rtype, "scene_tracker");
    assert_eq!(
        tracker_row.payload["time"],
        json!("dusk"),
        "tracker verbatim"
    );
    assert_eq!(
        tracker_row.payload["location"],
        json!("the gate"),
        "tracker verbatim"
    );

    // D3's server-side truth proof (T1's pin shape, story_pack.rs
    // precedent): the data a future `lore_query` impl would serve is
    // correct and GM-only — and the cross-process leg holds (the
    // mcp-lore child opened this same store file read-only).
    let surface = store
        .get_lore_record("lore.town.pass-surface")
        .expect("get surface lore")
        .expect("surface lore materialized");
    assert_eq!(surface.visibility, Visibility::Player);
    assert!(
        surface.body.get("summary").is_some(),
        "surface carries summary"
    );
    assert!(
        surface.body.get("truth").is_none(),
        "surface carries NO truth key"
    );
    assert!(
        !surface.body.to_string().contains(DEEP_TRUTH),
        "surface body must not leak the deep answer"
    );

    let deep = store
        .get_lore_record("lore.town.pass-deep")
        .expect("get deep lore")
        .expect("deep lore materialized");
    assert_eq!(deep.visibility, Visibility::Gm);
    assert_eq!(
        deep.body["truth"],
        json!(DEEP_TRUTH),
        "the deep answer is the fixture verbatim"
    );

    let player_lore = store
        .list_lore_by_visibility(Visibility::Player)
        .expect("player lore list");
    assert!(
        player_lore
            .iter()
            .any(|record| record.id == entity_id("lore.town.pass-surface")),
        "player visibility includes the surface record"
    );
    assert!(
        !player_lore
            .iter()
            .any(|record| record.id == entity_id("lore.town.pass-deep")),
        "player visibility EXCLUDES the deep record"
    );
    let gm_lore = store
        .list_lore_by_visibility(Visibility::Gm)
        .expect("gm lore list");
    assert!(
        gm_lore
            .iter()
            .any(|record| record.id == entity_id("lore.town.pass-deep")),
        "gm visibility includes the deep record"
    );
}
