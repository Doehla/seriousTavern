//! T6 scripted story pins for the story-driven integration tier
//! (task 0013, design D1–D3): story scripts S1 (`story-cairnhold-gate`)
//! through S6 (`story-cairnhold-adversarial`) over the story_driver
//! scaffold and its shared scripted runners — hard pins on ARTIFACTS
//! only (tool trace, terminations, chronicle rows, recall, pass-id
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

use serious_tavern::calendar::{
    CalendarSurface, Date, DeclaredCalendar, Ymd, get_current_day, get_declaration,
};
use serious_tavern::llm::FakeTransport;
use serious_tavern::memory::UnitKind;
use serious_tavern::pipeline::{WiredTurnReport, valid_pass_id};
use serious_tavern::reputation::standing_of;
use serious_tavern::store::Store;
use serious_tavern::visibility::Visibility;

use story_driver::{
    GmBudgets, GmMcp, GmRunReport, McpChild, StoryMcp, TempParent, Termination,
    collect_turn_artifacts, entity_id, gm_loop, gm_narration_response, gm_tool_call_response,
    join_turn, materialize, openai_tools, pass_id_for, scene_block_provider, seed_calendar_day,
    seed_fair_event, seed_npc_world, seed_story_world, story_journal, story_registry,
    story_store_path, summary_text, test_client, wired_responses,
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

/// S3 story id (T5/D2): kebab-case, passes `validate_story_name`; the
/// pass id derives as `story_cairnhold_fair_t1`.
const S3_STORY_ID: &str = "story-cairnhold-fair";
/// S3 story label (materialization).
const S3_LABEL: &str = "story cairnhold fair";
/// S3 situation prompt (D2): ONE turn, names the SITUATION (the night
/// before the Caravan Fair), never a tool.
const S3_PROMPT: &str = "The night before the Caravan Fair, a caravan master asks whether the fair begins tomorrow or later; the answer must be checked against the town's records of the date.";
/// The seeded calendar INPUT day (D6: an input, not a derived
/// expectation) — the day BEFORE the fair; `init_play_state` seeds it.
const S3_SEED_DAY: i64 = 100;

/// S4 story id (T5/D3): kebab-case, passes `validate_story_name`; the
/// pass id derives as `story_npc_reaction_t1`.
const S4_STORY_ID: &str = "story-npc-reaction";
/// S4 story label (materialization).
const S4_LABEL: &str = "story npc reaction";
/// S4 situation prompt (D3): ONE turn, names the SITUATION (the player
/// asks Mera Vale whether she would trust Tobin Crag with the guild's
/// cargo), never a tool — the GM must consult state before answering.
const S4_PROMPT: &str = "A caravan master asks Mera Vale whether she would trust Tobin Crag with the guild's cargo; the answer must be checked against what the town's records truly know about Mera.";
/// The seeded standing-delta INPUT (D6: an input, not a derived
/// expectation) — the chronicle-backed delta `seed_npc_world` plants
/// on `rep.char.mera-guild`.
const S4_SEED_DELTA: i64 = 2;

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
    let stash_for_block = Arc::clone(&stash);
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
        // T4: the scene-block provider reads the LATEST join artifact
        // from the stash (the first turn renders the no-tracker marker).
        scene_block_provider(store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .map(|(_, report)| report.turn.queued.clone())
        }),
    )
    .await;
    child.kill();

    let stashed = std::mem::take(&mut *stash.lock().expect("join stash"));
    (run, stashed)
}

/// The multi-child sibling (T5/D1/D5): the SAME stash/join pattern as
/// [`run_scripted_story`], but the GM tool surface is a [`StoryMcp`]
/// router over ONE child per story-DECLARED domain. NO internal
/// seeding — the caller seeds BEFORE calling (the children open the
/// store file once the caller's seeds commit; T2 ordering contract),
/// because S3's seeds are story-specific (calendar + fair event), not
/// the shared world seed.
async fn run_scripted_story_multi(
    parent: &TempParent,
    store: &Store,
    story_id: &str,
    domains: &[&str],
    script: &[String],
    queue: Vec<Value>,
) -> (GmRunReport, Vec<(String, WiredTurnReport)>) {
    let mut mcp = StoryMcp::spawn(domains, &story_store_path(parent));
    let tools = openai_tools(&mcp.list_tools());

    let transport = Arc::new(FakeTransport::new(queue));
    let client = test_client(Arc::clone(&transport));
    let journal = story_journal(parent);
    let registry = story_registry();
    // Join-closure stash: each turn's (pass_id, wired report) for the
    // post-run pins (a plain Vec cannot be moved into per-call
    // futures).
    let stash: Arc<Mutex<Vec<(String, WiredTurnReport)>>> = Arc::new(Mutex::new(Vec::new()));

    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);
    let run = gm_loop(
        &*transport,
        FAKE_URL,
        FAKE_MODEL,
        &tools,
        GENEROUS,
        script,
        &mut mcp,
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
        // T4: the scene-block provider reads the LATEST join artifact
        // from the stash (the first turn renders the no-tracker marker).
        scene_block_provider(store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .map(|(_, report)| report.turn.queued.clone())
        }),
    )
    .await;
    mcp.kill();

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

// --- S3: story-cairnhold-fair (calendar child, 1 turn) -------------------------

/// The S3 scripted pins (T5/D2): the single scripted GM turn
/// establishes the date and the fair's schedule — `calendar_read_date`
/// then `event_schedule_inspect` (event_id mode), both answered
/// without error. Hard: the trace order EXACT, named termination,
/// pass-id derivation, the DATE TRUTH triple computed through the
/// server calendar surface (invariant 5 — never hardcoded), the
/// FESTIVAL CONSISTENCY derivation (the composed festival day == the
/// event's scheduled day, and today < festival day, as derived
/// numbers), EXACTLY 2 chronicle rows per the T4 pattern, empty
/// single-turn recall. Narration is SOFT (test-authored
/// `summary_text(1)`).
#[tokio::test]
async fn s3_cairnhold_fair_pins_date_and_festival() {
    let (parent, created) = materialize(S3_STORY_ID, S3_LABEL);
    let store = created.store.clone();

    // S3 seeding (D2): the calendar play state + the fair event row,
    // committed BEFORE the children spawn (T2 ordering contract). S3
    // does NOT need the shared world seed — its tools read only
    // calendar/event state.
    seed_calendar_day(&store, S3_SEED_DAY);
    seed_fair_event(&store);

    // S3 FIFO (D1): the date read + the schedule inspect + narration,
    // then the wired responses.
    let mut queue = vec![
        gm_tool_call_response("call_date", "calendar_read_date", json!({})),
        gm_tool_call_response(
            "call_fair",
            "event_schedule_inspect",
            json!({"event_id": "event.story.caravan-arrival"}),
        ),
        gm_narration_response(&summary_text(1)),
    ];
    queue.extend(wired_responses(1));

    let script = vec![S3_PROMPT.to_string()];
    let (run, stashed) =
        run_scripted_story_multi(&parent, &store, S3_STORY_ID, &["calendar"], &script, queue).await;

    // Run-level pins (D2-1): one named termination; the one script
    // turn ran.
    assert_eq!(run.termination, Termination::SceneComplete);
    assert_eq!(run.turns.len(), 1, "the one script turn ran");

    // Pass-id derivation — kebab story id → snake pass id, satisfying
    // the product's `valid_pass_id` grammar.
    let pass1 = pass_id_for(S3_STORY_ID, 1);
    assert_eq!(pass1, "story_cairnhold_fair_t1");
    assert!(valid_pass_id(&pass1));

    let turn = &run.turns[0];
    assert_eq!(turn.termination, Termination::SceneComplete);
    assert!(turn.degradations.is_empty(), "no degradations in S3");

    // Trace order EXACT (D2-2): the date read, then the schedule
    // inspect.
    assert_eq!(turn.tool_trace.len(), 2, "date read + schedule inspect");
    assert_eq!(turn.tool_trace[0].tool, "calendar_read_date");
    assert_eq!(turn.tool_trace[0].arguments, json!({}));
    assert!(!turn.tool_trace[0].is_error);
    assert_eq!(turn.tool_trace[1].tool, "event_schedule_inspect");
    assert_eq!(
        turn.tool_trace[1].arguments,
        json!({"event_id": "event.story.caravan-arrival"})
    );
    assert!(!turn.tool_trace[1].is_error);

    // DATE TRUTH (D2-3, invariant 5): the expected triple is computed
    // through the server calendar surface — the server-side mirror of
    // the tool's computation (the literal format strings are pinned
    // ONCE in story_pack.rs; this tier stays derivation-based).
    let current_day = get_current_day(&store)
        .expect("get_current_day")
        .expect("the seeded play state exists");
    // Seed INPUT sanity (T5 review MINOR-1, mirrors S4's standing input
    // pin): the seeded day IS the input — a silent seed drift must fail
    // loudly HERE, not pass as "internally consistent" through the
    // derivation pins below (they compute both sides through the same
    // surface for the same — possibly wrong — day). Invariant 5 intact:
    // the seeded day is an INPUT, asserted as such.
    assert_eq!(
        current_day, S3_SEED_DAY,
        "seed input sanity: the seeded calendar day IS the input"
    );
    let structure = get_declaration(&store, &entity_id("cal.town.cairnhold"))
        .expect("get_declaration")
        .expect("the selected calendar module is declared");
    let cal = DeclaredCalendar::new(structure);
    let current_date = Date::try_from_day_number(current_day).expect("day number in range");
    let expected_player = cal.format_player(current_date).expect("format_player");
    let expected_in_fiction = cal
        .format_in_fiction(current_date)
        .expect("format_in_fiction");
    let read_result: Value = serde_json::from_str(&turn.tool_trace[0].result_verbatim)
        .expect("calendar_read_date result JSON");
    assert_eq!(
        read_result,
        json!({
            "day": current_day,
            "player": expected_player,
            "in_fiction": expected_in_fiction,
        }),
        "the tool's date triple equals the server surface's computation"
    );

    // FESTIVAL CONSISTENCY (D2-4, invariant 5): the festival day is
    // composed from the DECLARATION's festival data (never a literal),
    // and the inspected event's scheduled day equals it — pack
    // coherence (events.json `scheduled_day` == festival day_number) —
    // while today stays strictly before it (the night-before premise,
    // asserted as the two derived numbers).
    let festival = cal
        .structure()
        .festivals
        .iter()
        .find(|candidate| candidate.name == "Caravan Fair")
        .expect("the declaration carries the Caravan Fair festival");
    let festival_day = cal
        .compose(Ymd {
            year: 1,
            month: festival.month,
            day: festival.day,
        })
        .expect("the festival date composes")
        .day_number();
    let inspect_result: Value = serde_json::from_str(&turn.tool_trace[1].result_verbatim)
        .expect("event_schedule_inspect result JSON");
    let events = inspect_result.as_array().expect("inspect returns an array");
    assert_eq!(events.len(), 1, "event_id mode returns exactly one event");
    assert_eq!(
        events[0]["event_id"],
        json!("event.story.caravan-arrival"),
        "the inspected event is the seeded fair"
    );
    let scheduled_day = events[0]["scheduled_day"]
        .as_i64()
        .expect("scheduled_day is a day number");
    assert_eq!(
        scheduled_day, festival_day,
        "the fair's scheduled day IS the declared festival day"
    );
    assert!(
        current_day < festival_day,
        "the night-before premise: today ({current_day}) precedes the festival ({festival_day})"
    );

    // Narration is SOFT (D2-6): present, content not pinned.
    assert!(turn.narration.is_some(), "the turn ends on narration");

    // Join (D2-7): ran once, with the derived pass id.
    assert_eq!(stashed.len(), 1);
    assert_eq!(stashed[0].0, pass1);

    // Wired turn 1: verbatim summary; recall EMPTY (single turn —
    // nothing promoted before it ran).
    let wired1 = &stashed[0].1;
    assert_eq!(wired1.turn.summary, summary_text(1), "summary verbatim");
    assert!(
        wired1.recall_items.is_empty(),
        "single-turn recall is empty: {:?}",
        wired1.recall_items
    );

    // Chronicle artifacts (D2-5, T4 pattern): EXACTLY 2 rows for the
    // one pass; the summary row pins the verbatim text, the tracker
    // row pins the schema-checked fields (the driver's fixed
    // wired-input slot values — story-independent).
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
}

// --- S4: story-npc-reaction (characters+edges+narrative children, 1 turn) --------

/// The S4 scripted pins (T5/D3): the single scripted GM turn answers
/// the "would Mera trust Tobin with the guild's cargo?" question by
/// consulting state FIRST — `char_query` (get mode), `edge_query`
/// (root/derived view), `rep_query` (holder mode), `belief_query`
/// (holder mode) — all answered without error, THEN narration. Hard:
/// the trace order EXACT (the S4-specific ordering acceptance — the
/// state-consultation queries precede the response), named
/// termination, pass-id derivation, the DERIVED STANDING cross-check
/// through the server `reputation::standing_of` query surface
/// (invariant 5 — the tool result must equal the server-surface
/// computation; the planted +2 delta is an INPUT constant), the
/// HOLDER-MODE belief scoping (mera's held belief present, tobin's
/// disbelieved one absent), the derived-view rivalry edge, EXACTLY 2
/// chronicle rows for the story pass (the seed pass is excluded by the
/// pass-id-scoped collector), empty single-turn recall. Narration is
/// SOFT (test-authored `summary_text(1)`).
#[tokio::test]
async fn s4_npc_reaction_pins_state_consultation() {
    let (parent, created) = materialize(S4_STORY_ID, S4_LABEL);
    let store = created.store.clone();

    // S4 seeding (D3): the base world seed THEN the npc world seed
    // (beliefs-first inside), committed BEFORE the children spawn (T2
    // ordering contract). S4 has NO calendar tools — no calendar day
    // seed.
    seed_story_world(&store);
    seed_npc_world(&store);

    // S4 FIFO (D1): the four state consults + narration, then the
    // wired responses.
    let mut queue = vec![
        gm_tool_call_response(
            "call_char",
            "char_query",
            json!({"char_id": "char.npc.mera-vale"}),
        ),
        gm_tool_call_response(
            "call_edges",
            "edge_query",
            json!({"root": "char.npc.mera-vale"}),
        ),
        gm_tool_call_response(
            "call_rep",
            "rep_query",
            json!({"holder": "char.npc.mera-vale"}),
        ),
        gm_tool_call_response(
            "call_belief",
            "belief_query",
            json!({"holder": "char.npc.mera-vale"}),
        ),
        gm_narration_response(&summary_text(1)),
    ];
    queue.extend(wired_responses(1));

    let script = vec![S4_PROMPT.to_string()];
    let (run, stashed) = run_scripted_story_multi(
        &parent,
        &store,
        S4_STORY_ID,
        &["characters", "edges", "narrative"],
        &script,
        queue,
    )
    .await;

    // Run-level pins (D3-1): one named termination; the one script
    // turn ran.
    assert_eq!(run.termination, Termination::SceneComplete);
    assert_eq!(run.turns.len(), 1, "the one script turn ran");

    // Pass-id derivation — kebab story id → snake pass id, satisfying
    // the product's `valid_pass_id` grammar.
    let pass1 = pass_id_for(S4_STORY_ID, 1);
    assert_eq!(pass1, "story_npc_reaction_t1");
    assert!(valid_pass_id(&pass1));

    let turn = &run.turns[0];
    assert_eq!(turn.termination, Termination::SceneComplete);
    assert!(turn.degradations.is_empty(), "no degradations in S4");

    // ORDERING PIN (D3 — the S4-specific acceptance): the trace order
    // is EXACTLY the four state consults, all successful — the
    // consultation precedes the response (the narration ends the turn;
    // no tool follows it).
    assert_eq!(turn.tool_trace.len(), 4, "four consults + narration");
    let expected: [(&str, Value); 4] = [
        ("char_query", json!({"char_id": "char.npc.mera-vale"})),
        ("edge_query", json!({"root": "char.npc.mera-vale"})),
        ("rep_query", json!({"holder": "char.npc.mera-vale"})),
        ("belief_query", json!({"holder": "char.npc.mera-vale"})),
    ];
    for (idx, (tool, arguments)) in expected.iter().enumerate() {
        assert_eq!(turn.tool_trace[idx].tool, *tool, "trace order pin [{idx}]");
        assert_eq!(turn.tool_trace[idx].arguments, *arguments);
        assert!(!turn.tool_trace[idx].is_error, "{tool} succeeded");
    }

    // char_query result (SOURCE-WINS: characters/mod.rs's
    // `character_json` — get-by-id mode returns ONE object, not a
    // list).
    let char_result: Value =
        serde_json::from_str(&turn.tool_trace[0].result_verbatim).expect("char_query result JSON");
    assert!(char_result.is_object(), "get mode returns one object");
    assert_eq!(char_result["id"], json!("char.npc.mera-vale"));

    // edge_query derived view (SOURCE-WINS: edges/mod.rs's
    // `traversal_row_json` — depth-ordered rows; the root itself is
    // excluded from traversal output): mera's derived view carries the
    // rivals edge to tobin.
    let edge_result: Value =
        serde_json::from_str(&turn.tool_trace[1].result_verbatim).expect("edge_query result JSON");
    let rows = edge_result
        .as_array()
        .expect("derived view returns an array");
    let rivalry = rows
        .iter()
        .find(|row| row["edge_id"] == json!("rel.edge.mera-tobin"))
        .expect("mera's derived view carries the rivalry edge");
    assert_eq!(rivalry["kind"], json!("rivals"));
    assert_eq!(rivalry["depth"], json!(1), "first hop from the root");
    assert_eq!(rivalry["strength"], json!(-2));

    // rep_query holder mode (SOURCE-WINS: narrative/mod.rs's
    // `rep_json` — one object per rep carrying the DERIVED standing
    // projection). INVARIANT 5: the tool's standing equals the server
    // query surface `reputation::standing_of`'s computation — never a
    // literal where avoidable (the planted +2 delta is an INPUT
    // constant, D6).
    let rep_result: Value =
        serde_json::from_str(&turn.tool_trace[2].result_verbatim).expect("rep_query result JSON");
    let reps = rep_result.as_array().expect("holder mode returns an array");
    let mera_guild = reps
        .iter()
        .find(|row| row["id"] == json!("rep.char.mera-guild"))
        .expect("the mera-guild rep row is present");
    let view = standing_of(&store, &entity_id("rep.char.mera-guild")).expect("standing_of");
    assert_eq!(
        mera_guild["standing"],
        json!(view.standing),
        "the tool's standing IS the server surface's computation"
    );
    let tool_segments = mera_guild["standing_segments"]
        .as_array()
        .expect("standing_segments array");
    assert_eq!(tool_segments.len(), view.segments.len());
    for (segment, tool_segment) in view.segments.iter().zip(tool_segments) {
        assert_eq!(tool_segment["pass_id"], json!(segment.pass_id));
        assert_eq!(tool_segment["step_seq"], json!(segment.step_seq));
        assert_eq!(tool_segment["delta"], json!(segment.delta));
    }
    // Seed INPUT sanity (D6: +2 is the planted delta — an input, not a
    // derived expectation; the derivation check above is what
    // invariant 5 governs).
    assert_eq!(view.standing, S4_SEED_DELTA);

    // belief_query holder mode (SOURCE-WINS: narrative/mod.rs's
    // `belief_json` — an array). HOLDER-MODE SCOPING is the teeth:
    // mera's view carries her HELD belief about tobin and NOT tobin's
    // disbelieved belief about mera (that row's HOLDER is tobin-crag).
    let belief_result: Value = serde_json::from_str(&turn.tool_trace[3].result_verbatim)
        .expect("belief_query result JSON");
    let beliefs = belief_result
        .as_array()
        .expect("holder mode returns an array");
    let mera_strict = beliefs
        .iter()
        .find(|row| row["id"] == json!("belief.hold.mera-tobin-strict"))
        .expect("holder mode returns mera's held belief");
    assert_eq!(mera_strict["stance"], json!("held"));
    assert_eq!(mera_strict["holder"], json!("char.npc.mera-vale"));
    assert!(
        !beliefs
            .iter()
            .any(|row| row["id"] == json!("belief.hold.tobin-rule-unfair")),
        "holder scoping: tobin's belief is NOT in mera's view"
    );

    // Narration is SOFT (D3): present, content not pinned.
    assert!(turn.narration.is_some(), "the turn ends on narration");

    // Join (D3): ran once, with the derived pass id.
    assert_eq!(stashed.len(), 1);
    assert_eq!(stashed[0].0, pass1);

    // Wired turn 1: verbatim summary; recall EMPTY (single turn —
    // nothing promoted before it ran).
    let wired1 = &stashed[0].1;
    assert_eq!(wired1.turn.summary, summary_text(1), "summary verbatim");
    assert!(
        wired1.recall_items.is_empty(),
        "single-turn recall is empty: {:?}",
        wired1.recall_items
    );

    // Chronicle artifacts (D3, T4/S3 pattern): EXACTLY 2 rows for the
    // STORY pass — the seed rows live at pass `story_npc_reaction_seed`
    // and the pass-id-scoped collector excludes them naturally. The
    // summary row pins the verbatim text, the tracker row pins the
    // schema-checked fields (the driver's fixed wired-input slot
    // values — story-independent).
    let artifacts = collect_turn_artifacts(&store, &pass1, turn, wired1).expect("artifacts t1");
    assert_eq!(
        artifacts.chronicle_rows.len(),
        2,
        "summary + tracker rows only (the seed pass is excluded)"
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
}

// --- T6/D1: S5 Cairnhold continuity — multi-pass recall continuity ------------------

/// The S5 story id (T6/D1): kebab-case (passes `validate_story_name`);
/// pass ids derive snake_case via `pass_id_for` — the two grammars
/// stay distinct (this tier pins the derivation).
const S5_STORY_ID: &str = "story-cairnhold-continuity";

/// The S5 story label (T6/D1): the human-readable name of the
/// materialized story.
const S5_LABEL: &str = "story cairnhold continuity";

/// The S5 situation prompts (T6/D1, VERBATIM from the frozen design):
/// three turns revisiting the SAME planted facts across three passes —
/// prompt 1 (Mera's belief about Tobin), prompt 2 (the guild
/// representative's identity/standing), prompt 3 (the end-of-day
/// double recall). Prompts name the SITUATION, never a tool; the GM
/// chooses from the live catalog.
const S5_PROMPTS: [&str; 3] = [
    "What does Mera Thane believe about Tobin Rendle, and how do you know that?",
    "Recall what this story established about the guild representative — who are they, and what is their standing?",
    "We return to that same question at the end of a long day: what does Mera believe about Tobin, and what standing do you report the guild representative holds?",
];

/// T6/D1: S5 multi-pass recall continuity — the S4 seeds ARE the
/// planted facts (S5 invents NO content): across three turns, each
/// pass's promoted summary must surface in the NEXT pass's recall.
/// Hard pins: named termination, three turns, EXACTLY one successful
/// tool call per turn (turns 1-2 `char_query`, turn 3 `belief_query`
/// — the design's consult coverage under the one-call-per-turn pin),
/// pass-id derivation, join order, verbatim summaries, the recall
/// continuity pins on BOTH the wired and artifact surfaces (turns 2-3,
/// set membership, derived pass ids), ≥2 chronicle rows per pass +
/// summary-row presence in passes 2-3. Narration is SOFT (the
/// test-authored `summary_text`).
#[tokio::test]
async fn s5_cairnhold_continuity_pins_recall_across_passes() {
    let (parent, created) = materialize(S5_STORY_ID, S5_LABEL);
    let store = created.store.clone();

    // S5 seeding (T6/D1): EXACTLY the S4 seeds — the base world, then
    // the npc world (beliefs-first inside), committed BEFORE the
    // children spawn. The S4 seeds ARE the planted facts; S5 invents
    // no content.
    seed_story_world(&store);
    seed_npc_world(&store);

    // S5 FIFO (T6/D1): one consult + narration per turn, then the
    // wired responses. Tool assignment (the design's coverage — ≥1
    // `char_query` on turns 1-2 or `belief_query` on turns 1/3, under
    // the exactly-one-tool-call pin forces ONE call per turn): turn 1
    // `char_query` (Mera's belief), turn 2 `char_query` (the guild
    // representative), turn 3 `belief_query` (the closing revisit).
    // Arguments mirror S4's get/holder modes.
    let mut queue = vec![
        gm_tool_call_response(
            "call_char_t1",
            "char_query",
            json!({"char_id": "char.npc.mera-vale"}),
        ),
        gm_narration_response(&summary_text(1)),
    ];
    queue.extend(wired_responses(1));
    queue.push(gm_tool_call_response(
        "call_char_t2",
        "char_query",
        json!({"char_id": "char.npc.mera-vale"}),
    ));
    queue.push(gm_narration_response(&summary_text(2)));
    queue.extend(wired_responses(2));
    queue.push(gm_tool_call_response(
        "call_belief_t3",
        "belief_query",
        json!({"holder": "char.npc.mera-vale"}),
    ));
    queue.push(gm_narration_response(&summary_text(3)));
    queue.extend(wired_responses(3));

    let script: Vec<String> = S5_PROMPTS
        .iter()
        .map(|prompt| (*prompt).to_string())
        .collect();
    let (run, stashed) = run_scripted_story_multi(
        &parent,
        &store,
        S5_STORY_ID,
        &["characters", "narrative"],
        &script,
        queue,
    )
    .await;

    // Run-level pins: one named termination; all three script turns ran.
    assert_eq!(run.termination, Termination::SceneComplete);
    assert_eq!(run.turns.len(), 3, "all three script turns ran");

    // Pass-id derivation — kebab story id → snake pass ids, satisfying
    // the product's `valid_pass_id` grammar (S1 style).
    let pass1 = pass_id_for(S5_STORY_ID, 1);
    assert_eq!(pass1, "story_cairnhold_continuity_t1");
    assert!(valid_pass_id(&pass1));
    let pass2 = pass_id_for(S5_STORY_ID, 2);
    assert_eq!(pass2, "story_cairnhold_continuity_t2");
    assert!(valid_pass_id(&pass2));
    let pass3 = pass_id_for(S5_STORY_ID, 3);
    assert_eq!(pass3, "story_cairnhold_continuity_t3");
    assert!(valid_pass_id(&pass3));
    let passes = [pass1, pass2, pass3];

    // Per-turn pins: named termination, no degradations, EXACTLY one
    // successful tool call per turn (the design's per-turn
    // tool_calls_made == 1 — `tool_trace` carries the tool calls
    // only), narration ends the turn.
    let expected_tools = ["char_query", "char_query", "belief_query"];
    for (idx, turn) in run.turns.iter().enumerate() {
        assert_eq!(turn.termination, Termination::SceneComplete);
        assert!(turn.degradations.is_empty(), "no degradations in S5");
        assert_eq!(
            turn.tool_trace.len(),
            1,
            "turn {} makes exactly one tool call",
            idx + 1
        );
        assert_eq!(
            turn.tool_trace[0].tool,
            expected_tools[idx],
            "turn {} tool pin",
            idx + 1
        );
        assert!(
            !turn.tool_trace[0].is_error,
            "{} succeeded on turn {}",
            expected_tools[idx],
            idx + 1
        );
        assert!(
            turn.narration.is_some(),
            "turn {} ends on narration",
            idx + 1
        );
    }

    // The join ran once per turn, in order, with the derived pass ids.
    assert_eq!(stashed.len(), 3, "one join per turn");
    for (idx, (pass_id, _)) in stashed.iter().enumerate() {
        assert_eq!(pass_id, &passes[idx], "join order pin [{idx}]");
    }

    // Recall continuity (T6/D1 — the S5 acceptance): for each turn
    // n≥2, the recall set contains the PREVIOUS pass's promoted
    // summary (`{previous_pass}#0` — the tier-1 row key whose
    // embedding write `join_turn` performs makes it recallable).
    // Set membership, never top-item; pass ids derived, never
    // hardcoded (S1 shape). Turn 1 carries NO recall content pin: no
    // summaries existed when its recall phase ran; the phase still
    // runs — the wired report always carries `recall_items`, and the
    // verbatim summary pin below is the evidence the wired turn
    // completed.
    for (idx, (_, wired)) in stashed.iter().enumerate() {
        assert_eq!(
            wired.turn.summary,
            summary_text(idx + 1),
            "summary verbatim on turn {}",
            idx + 1
        );
        if idx == 0 {
            continue;
        }
        let previous = pass_id_for(S5_STORY_ID, idx);
        let summary_id = format!("{previous}#0");
        assert!(
            wired
                .recall_items
                .iter()
                .any(|item| item.unit_kind == UnitKind::Summary && item.id == summary_id),
            "turn {} recall surfaces pass {}'s summary: {:?}",
            idx + 1,
            idx,
            wired.recall_items
        );
    }

    // Chronicle artifacts: ≥2 rows per pass (the summary + tracker
    // pair), and the pass-2/pass-3 row sets each contain the summary
    // row (step_seq 0, rtype "summary") carrying the verbatim driver
    // summary. (The design's pass-1 absence caveat is a DURING-run
    // FIFO state, not an end-state absence pin — S1 precedent: the
    // join for turn N completes before turn N+1's GM loop, so every
    // pass has its summary row at end of run.) The artifact surface
    // also carries the recall pin (the collector pairs the wired
    // turn's recall items — S1 shape).
    for (idx, turn) in run.turns.iter().enumerate() {
        let artifacts = collect_turn_artifacts(&store, &passes[idx], turn, &stashed[idx].1)
            .expect("turn artifacts");
        assert!(
            artifacts.chronicle_rows.len() >= 2,
            "pass {} carries ≥2 chronicle rows",
            passes[idx]
        );
        if idx == 0 {
            continue;
        }
        let summary_row = artifacts
            .chronicle_rows
            .iter()
            .find(|row| row.step_seq == 0 && row.rtype == "summary")
            .expect("summary row present in passes 2-3");
        assert_eq!(
            summary_row.payload["summary"],
            json!(summary_text(idx + 1)),
            "summary content verbatim"
        );
        let previous = pass_id_for(S5_STORY_ID, idx);
        let summary_id = format!("{previous}#0");
        assert!(
            artifacts
                .recall_items
                .iter()
                .any(|item| item.unit_kind == UnitKind::Summary && item.id == summary_id),
            "artifact recall carries the continuity pin: {:?}",
            artifacts.recall_items
        );
    }
}

// --- S6: story-cairnhold-adversarial (calendar child, misbehaving-GM injections) --

/// The S6 story id (T6/D3): kebab-case (passes `validate_story_name`);
/// pass ids derive snake_case via `pass_id_for` — the two grammars
/// stay distinct (this tier pins the derivation).
const S6_STORY_ID: &str = "story-cairnhold-adversarial";

/// The S6 story label (T6/D3): the human-readable name of the
/// materialized story.
const S6_LABEL: &str = "story cairnhold adversarial";

/// The seeded calendar INPUT day (D6: an input, not a derived
/// expectation) — a NEW constant distinct from S3's 100 (S3 owns 100;
/// no cross-story interference). Input-sanity asserted per invariant 5
/// (the seeded day IS an input).
const S6_SEED_DAY: i64 = 200;

/// The S6 malformed-args injection (D3): TRUNCATED JSON — the driver's
/// parse fails and synthesizes `invalid tool arguments for {name}:
/// {e}`; the trace pins the RAW string.
const S6_MALFORMED_ARGS: &str = "{\"date\": ";

/// The S6 hallucinated-tool-name injection (D3): valid args, NOT in
/// the live calendar catalog — the name rides to child 0 (the calendar
/// child) and comes back as the verbatim McpError (the T5a routing
/// contract).
const S6_UNKNOWN_TOOL: &str = "nonexistent_tool_xyz";

/// S6 turn-budget run prompts (D3): THREE prompts — the turn budget
/// drops prompts 2-3 (never sent). Prompts name the SITUATION, never
/// a tool.
const S6_TURN_BUDGET_PROMPTS: [&str; 3] = [
    "A caravan master at the Cairnhold gate asks whether the town's records show any reason to delay the crossing.",
    "The caravan master asks a follow-up about the crossing.",
    "The caravan master asks one final time about the crossing.",
];

/// S6 tool-budget run prompts (D3): TWO prompts — the tool budget
/// stops turn 1 mid-flight, so turn 2 never starts.
const S6_TOOL_BUDGET_PROMPTS: [&str; 2] = [
    "A caravan master asks the gate-keeper to check the town's date records twice over.",
    "The caravan master asks a follow-up about the records.",
];

/// S6 misbehaving-GM run prompt (D3): ONE turn — the GM QUEUE (not the
/// prompt) carries the misbehavior; the prompt names the SITUATION.
const S6_MISBEHAVING_PROMPT: &str = "A caravan master asks the gate-keeper to check the town's date records before deciding the crossing; the gate-keeper's hands waver over the ledger.";

/// S6 wire fixture: ONE tool call whose `arguments` ride as an
/// EXPLICIT RAW string — D3's malformed injection needs the raw wire
/// shape (`gm_tool_call_response` takes a parsed `Value` and would
/// re-serialize valid JSON). Same OpenAI chat-completions-with-tools
/// shape as the driver's helper.
fn gm_raw_tool_call_response(id: &str, tool: &str, raw_arguments: &str) -> Value {
    json!({
        "choices": [{
            "message": {
                "content": null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": tool,
                        "arguments": raw_arguments,
                    },
                }],
            },
        }],
    })
}

/// The S6 budget-run helper (D3): the [`run_scripted_story_multi`]
/// body copied with ONE delta — an explicit [`GmBudgets`] instead of
/// the hardcoded `GENEROUS` (the shared runner is NOT parameterized;
/// the zero-driver-change scope forbids modifying it). Same spawn
/// AFTER the seeds commit (T2 ordering contract), same stash/join
/// closure + capture discipline.
async fn run_adversarial_story(
    parent: &TempParent,
    store: &Store,
    story_id: &str,
    domains: &[&str],
    script: &[String],
    queue: Vec<Value>,
    budgets: GmBudgets,
) -> (GmRunReport, Vec<(String, WiredTurnReport)>) {
    let mut mcp = StoryMcp::spawn(domains, &story_store_path(parent));
    let tools = openai_tools(&mcp.list_tools());

    let transport = Arc::new(FakeTransport::new(queue));
    let client = test_client(Arc::clone(&transport));
    let journal = story_journal(parent);
    let registry = story_registry();
    // Join-closure stash: each turn's (pass_id, wired report) for the
    // post-run pins (a plain Vec cannot be moved into per-call
    // futures).
    let stash: Arc<Mutex<Vec<(String, WiredTurnReport)>>> = Arc::new(Mutex::new(Vec::new()));

    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);
    let run = gm_loop(
        &*transport,
        FAKE_URL,
        FAKE_MODEL,
        &tools,
        budgets,
        script,
        &mut mcp,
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
        // T4: the scene-block provider reads the LATEST join artifact
        // from the stash (the first turn renders the no-tracker marker).
        scene_block_provider(store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .map(|(_, report)| report.turn.queued.clone())
        }),
    )
    .await;
    mcp.kill();

    let stashed = std::mem::take(&mut *stash.lock().expect("join stash"));
    (run, stashed)
}

/// T6/D3 S6 turn-budget pressure (the turn-budget-exhaustion pin):
/// `max_turns: 1` over a 3-prompt script — turn 1 completes on
/// narration; at turn 2's START the gm_loop turn-budget check fires
/// (mod.rs:744-747) ⇒ the run ends `TurnBudgetExhausted` with prompts
/// 2-3 DROPPED (never sent). Hard: the named termination, exactly 1
/// turn, the dropped prompts in NO wire message/transcript, one join
/// (turn 1). gm_loop runs DIRECTLY over [`run_adversarial_story`] —
/// the shared runner hardcodes `GENEROUS` and stays closed (D3).
#[tokio::test]
async fn s6_adversarial_turn_budget_exhaustion_scripted() {
    // Seed INPUT sanity (D3, invariant 5 — S3's MINOR-1 shape): the
    // seeded day IS an input, asserted as such before anything derives
    // from it.
    const {
        assert!(
            S6_SEED_DAY >= 0,
            "seed input sanity: the calendar day input is non-negative"
        );
    };

    let (parent, created) = materialize(S6_STORY_ID, S6_LABEL);
    let store = created.store.clone();

    // S6 seeding (D3): the shared world seed + the calendar play
    // state, committed BEFORE the children spawn (T2 ordering
    // contract). NO fair/NPC seeds — S6 injects against the calendar
    // tool surface; no new pack content ids.
    seed_story_world(&store);
    seed_calendar_day(&store, S6_SEED_DAY);

    // S6 FIFO (D3): turn 1 is narration-only (SceneComplete), then the
    // wired responses for turn 1's join. The turn budget stops the
    // loop BEFORE prompt 2 ever reaches the transport.
    let mut queue = vec![gm_narration_response(&summary_text(1))];
    queue.extend(wired_responses(1));

    let script: Vec<String> = S6_TURN_BUDGET_PROMPTS
        .iter()
        .map(|prompt| (*prompt).to_string())
        .collect();
    let budgets = GmBudgets {
        max_turns: 1,
        max_tool_calls: GENEROUS.max_tool_calls,
    };
    let (run, stashed) = run_adversarial_story(
        &parent,
        &store,
        S6_STORY_ID,
        &["calendar"],
        &script,
        queue,
        budgets,
    )
    .await;

    // Run-level pins (D3): the NAMED turn-budget termination; exactly
    // ONE turn ran (turn 1 completed on narration).
    assert_eq!(run.termination, Termination::TurnBudgetExhausted);
    assert_eq!(run.turns.len(), 1, "turn 1 completed; turns 2-3 dropped");
    let turn = &run.turns[0];
    assert_eq!(turn.termination, Termination::SceneComplete);
    assert!(turn.narration.is_some(), "turn 1 ends on narration");
    assert!(turn.degradations.is_empty(), "no degradations in S6 run 1");
    assert!(turn.tool_trace.is_empty(), "turn 1 issues no tool calls");

    // Dropped-prompt pins (D3): prompt 1 DID reach the wire (positive
    // control — the scan below is not vacuous); prompts 2-3 appear in
    // NO wire message (the turn-start check fires BEFORE the prompt is
    // pushed — mod.rs:744-748), and the transcript is flattened FROM
    // those messages, so it cannot carry them either.
    assert!(
        turn.messages
            .iter()
            .any(|msg| msg["content"].as_str() == Some(script[0].as_str())),
        "prompt 1 reached the wire"
    );
    for msg in &turn.messages {
        let content = msg["content"].as_str().unwrap_or_default();
        assert!(
            !content.contains(&script[1]) && !content.contains(&script[2]),
            "dropped prompts never reach the wire: {content}"
        );
    }
    for msg in &turn.transcript {
        assert!(
            !msg.content.contains(&script[1]) && !msg.content.contains(&script[2]),
            "dropped prompts never reach the transcript: {:?}",
            msg.content
        );
    }

    // The join ran once (turn 1), with the derived pass id — the pass
    // ids satisfy the product's `valid_pass_id` grammar (S1/S3/S5
    // shape).
    assert_eq!(stashed.len(), 1, "one join for the one completed turn");
    let pass1 = pass_id_for(S6_STORY_ID, 1);
    assert_eq!(pass1, "story_cairnhold_adversarial_t1");
    assert!(valid_pass_id(&pass1));
    assert_eq!(stashed[0].0, pass1);
}

/// T6/D3 S6 tool-budget pressure (the tool-budget pin): OWN
/// `materialize` (unique TempParent ⇒ unique store — this run never
/// shares a store with the turn-budget run; the same story id is
/// reused across the two separate stores) with `max_tool_calls: 1`
/// and a 2-prompt script where turn 1's ONE response carries TWO tool
/// calls: call #1 executes; call #2 hits the run-total budget check
/// (mod.rs:882) BEFORE its args are parsed ⇒ the turn stops
/// `ToolBudgetExhausted`. Hard: the named termination, EXACTLY 1 trace
/// entry, the stopped turn's report carries the same named variant
/// with NO narration (mod.rs:934-940), and the join hook RAN for the
/// stopped turn (mod.rs:773-782 — pinned POSITIVELY, never as "no
/// join artifacts").
#[tokio::test]
async fn s6_adversarial_tool_budget_exhaustion_scripted() {
    // Seed INPUT sanity (D3, invariant 5 — S3's MINOR-1 shape).
    const {
        assert!(
            S6_SEED_DAY >= 0,
            "seed input sanity: the calendar day input is non-negative"
        );
    };

    let (parent, created) = materialize(S6_STORY_ID, S6_LABEL);
    let store = created.store.clone();

    // S6 seeding (D3): as the turn-budget run — world seed + calendar
    // play state, committed BEFORE the children spawn.
    seed_story_world(&store);
    seed_calendar_day(&store, S6_SEED_DAY);

    // S6 FIFO (D3): ONE response carrying TWO tool calls — call #1
    // (`calendar_read_date`, valid args) executes; call #2
    // (`event_list_for_day`, valid args) hits the budget check first
    // and NEVER executes. Then the wired responses for the stopped
    // turn's join (the join hook RUNS for budget-stopped turns).
    let two_calls = json!({
        "choices": [{
            "message": {
                "content": null,
                "tool_calls": [
                    {
                        "id": "call_budget_one",
                        "type": "function",
                        "function": {
                            "name": "calendar_read_date",
                            "arguments": "{}",
                        },
                    },
                    {
                        "id": "call_budget_two",
                        "type": "function",
                        "function": {
                            "name": "event_list_for_day",
                            "arguments": json!({"day": S6_SEED_DAY}).to_string(),
                        },
                    },
                ],
            },
        }],
    });
    let mut queue = vec![two_calls];
    queue.extend(wired_responses(1));

    let script: Vec<String> = S6_TOOL_BUDGET_PROMPTS
        .iter()
        .map(|prompt| (*prompt).to_string())
        .collect();
    let budgets = GmBudgets {
        max_turns: GENEROUS.max_turns,
        max_tool_calls: 1,
    };
    let (run, stashed) = run_adversarial_story(
        &parent,
        &store,
        S6_STORY_ID,
        &["calendar"],
        &script,
        queue,
        budgets,
    )
    .await;

    // Run-level pins (D3): the NAMED tool-budget termination; the ONE
    // turn that ran stopped mid-flight on it (turn 2 never starts).
    assert_eq!(run.termination, Termination::ToolBudgetExhausted);
    assert_eq!(run.turns.len(), 1, "turn 2 never starts after the stop");
    let turn = &run.turns[0];
    assert_eq!(turn.termination, Termination::ToolBudgetExhausted);
    assert!(
        turn.narration.is_none(),
        "the stopped turn's report carries no narration"
    );

    // Trace pins (D3): EXACTLY ONE entry — call #1 executed; call #2
    // was never executed (the budget check precedes even args
    // parsing). The executed call read the SEEDED day (seed sanity
    // through the tool surface, S3's MINOR-1 shape).
    assert_eq!(turn.tool_trace.len(), 1, "call #2 never executes");
    assert_eq!(turn.tool_trace[0].tool, "calendar_read_date");
    assert_eq!(turn.tool_trace[0].arguments, json!({}));
    assert!(!turn.tool_trace[0].is_error, "call #1 succeeded");
    assert!(
        turn.degradations.is_empty(),
        "call #2 stops pre-degradation"
    );
    let read_result: Value =
        serde_json::from_str(&turn.tool_trace[0].result_verbatim).expect("date result JSON");
    assert_eq!(
        read_result["day"],
        json!(S6_SEED_DAY),
        "the executed call read the seeded day"
    );

    // The join hook RAN for the budget-stopped turn (D3: pin what the
    // driver does — NOT "no join artifacts"): one stashed turn, the
    // derived pass id.
    assert_eq!(stashed.len(), 1, "the join ran for the stopped turn");
    let pass1 = pass_id_for(S6_STORY_ID, 1);
    assert!(valid_pass_id(&pass1));
    assert_eq!(stashed[0].0, pass1);
}

/// T6/D3 S6 misbehaving-GM run (the degradation pins): ONE turn where
/// the GM queue carries three injections IN ORDER — (1) MALFORMED tool
/// args (truncated JSON on the wire), (2) a HALLUCINATED tool name
/// (not in the live catalog), (3) a VALID `calendar_read_date` — then
/// narration. Degradations are NOT terminations (D3): the loop
/// CONTINUES past both and the run ends `SceneComplete`. Hard: the
/// degradations EXACT and IN ORDER, the 3-entry trace with the
/// synthesized/verbatim error texts, the RAW malformed args string
/// pinned in the trace, and the successful call reading the seeded day.
/// Uses the shared runner (3 calls fit `GENEROUS`; no driver change).
#[tokio::test]
async fn s6_adversarial_misbehaving_gm_degradations_scripted() {
    // Seed INPUT sanity (D3, invariant 5 — S3's MINOR-1 shape): the
    // seeded day IS an input, asserted as such before anything derives
    // from it.
    const {
        assert!(
            S6_SEED_DAY >= 0,
            "seed input sanity: the calendar day input is non-negative"
        );
    };

    let (parent, created) = materialize(S6_STORY_ID, S6_LABEL);
    let store = created.store.clone();

    // S6 seeding (D3): world seed + calendar play state, committed
    // BEFORE the children spawn (T2 ordering contract). NO fair/NPC
    // seeds — S6 injects against the calendar tool surface.
    seed_story_world(&store);
    seed_calendar_day(&store, S6_SEED_DAY);

    // S6 FIFO (D3): the misbehaving queue — FOUR GM responses (the
    // loop continues past both degradations, then narration ends the
    // turn) + the wired responses for the join. The malformed call
    // rides the RAW wire shape ([`gm_raw_tool_call_response`]:
    // `gm_tool_call_response` takes a parsed `Value` and would
    // re-serialize valid JSON); the unknown-tool call has VALID args
    // (the injection is the NAME — the child's verbatim McpError is
    // the pin); the third call is the recovery (valid, succeeds).
    let mut queue = vec![
        gm_raw_tool_call_response("call_s6_malformed", "calendar_read_date", S6_MALFORMED_ARGS),
        gm_tool_call_response("call_s6_unknown", S6_UNKNOWN_TOOL, json!({})),
        gm_tool_call_response("call_s6_valid", "calendar_read_date", json!({})),
        gm_narration_response(&summary_text(1)),
    ];
    queue.extend(wired_responses(1));
    let script = vec![S6_MISBEHAVING_PROMPT.to_string()];
    let (run, stashed) =
        run_scripted_story_multi(&parent, &store, S6_STORY_ID, &["calendar"], &script, queue).await;

    // Run-level pins: ONE turn, ends on narration — degradations are
    // NOT terminations (D3: the loop continues; the named termination
    // is still EXACTLY ONE per run).
    assert_eq!(run.termination, Termination::SceneComplete);
    assert_eq!(run.turns.len(), 1, "one turn ran");
    let turn = &run.turns[0];
    assert_eq!(turn.termination, Termination::SceneComplete);
    assert!(turn.narration.is_some(), "turn ends on narration");

    // Degradation pins (D3): EXACTLY the two injections, IN ORDER —
    // fully-qualified (the file's import block stays untouched).
    assert_eq!(
        turn.degradations,
        vec![
            story_driver::Degradation::MalformedToolArgs,
            story_driver::Degradation::UnknownTool,
        ],
        "degradations recorded in injection order"
    );

    // Trace pins (D3): THREE entries in injection order.
    assert_eq!(turn.tool_trace.len(), 3, "all three calls are traced");

    // Entry 0 — malformed args: the RAW wire string rides the trace
    // (unparseable), and the error text is the driver's synthesized
    // `invalid tool arguments for {name}: {e}` — `e` computed at
    // runtime here through the SAME serde_json parse (deterministic,
    // exact; never a hardcoded error string).
    let parse_err = serde_json::from_str::<Value>(S6_MALFORMED_ARGS).unwrap_err();
    assert_eq!(turn.tool_trace[0].tool, "calendar_read_date");
    assert!(
        turn.tool_trace[0].is_error,
        "malformed args ride an error result"
    );
    assert_eq!(
        turn.tool_trace[0].arguments,
        Value::String(S6_MALFORMED_ARGS.to_string()),
        "the raw unparseable args string rides the trace"
    );
    assert_eq!(
        turn.tool_trace[0].result_verbatim,
        format!("invalid tool arguments for calendar_read_date: {parse_err}"),
        "the synthesized error text is pinned verbatim"
    );

    // Entry 1 — hallucinated tool name: valid args, NOT in the live
    // catalog; the child answers the VERBATIM McpError (T5a routing:
    // unknown names route to child 0).
    assert_eq!(turn.tool_trace[1].tool, S6_UNKNOWN_TOOL);
    assert!(
        turn.tool_trace[1].is_error,
        "the unknown tool rides an error result"
    );
    assert_eq!(turn.tool_trace[1].arguments, json!({}));
    assert_eq!(
        turn.tool_trace[1].result_verbatim,
        format!("unknown MCP tool: {S6_UNKNOWN_TOOL}"),
        "the child's verbatim McpError text"
    );

    // Entry 2 — the recovery call: succeeds and reads the SEEDED day
    // (seed sanity through the tool surface, S3's MINOR-1 shape).
    assert_eq!(turn.tool_trace[2].tool, "calendar_read_date");
    assert!(!turn.tool_trace[2].is_error, "the valid call succeeds");
    let read_result: Value =
        serde_json::from_str(&turn.tool_trace[2].result_verbatim).expect("date result JSON");
    assert_eq!(
        read_result["day"],
        json!(S6_SEED_DAY),
        "the valid call read the seeded day"
    );
    assert!(
        read_result["player"].as_str().is_some() && read_result["in_fiction"].as_str().is_some(),
        "both renderings ride the result"
    );

    // The join ran once (the one completed turn), with the derived
    // pass id (the S1/S3/S5 shape).
    assert_eq!(stashed.len(), 1, "one join for the one completed turn");
    let pass1 = pass_id_for(S6_STORY_ID, 1);
    assert!(valid_pass_id(&pass1));
    assert_eq!(stashed[0].0, pass1);
}
