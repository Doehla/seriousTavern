//! T2 pins for the story-driven integration tier (task 0013, design
//! D6–D8): the scripted S1-style story run (D7) + the cross-process
//! store-visibility pin (D6) + the named-termination/degradation unit
//! pins (D3). Everything runs over the ONE shared scripted transport —
//! zero network, zero wall clock, zero env dependence in the default
//! path.

mod story_driver;

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use serious_tavern::calendar::Date;
use serious_tavern::llm::FakeTransport;
use serious_tavern::memory::UnitKind;
use serious_tavern::pipeline::{QueuedTracker, WiredTurnReport};
use serious_tavern::rules;
use serious_tavern::store::{EventRecord, create_event};
use serious_tavern::visibility::Visibility;

use story_driver::{
    Degradation, GmBudgets, GmRunReport, McpChild, SCENE_BLOCK_HEADER, SCENE_BLOCK_NO_DATE,
    SCENE_BLOCK_NO_EVENTS, SCENE_BLOCK_NO_PCS, SCENE_BLOCK_NO_TRACKER, Termination,
    collect_turn_artifacts, entity_id, gm_loop, gm_narration_response, gm_tool_call_response,
    join_turn, materialize, openai_tools, pass_id_for, scene_block_provider, seed_calendar_day,
    seed_fair_event, seed_scene_block_world, seed_story_world, story_journal, story_registry,
    story_store_path, summary_text, test_client, wired_responses,
};

/// The story id (D7): `story-loop-pins` passes `validate_story_name`;
/// pass ids derive as `story_loop_pins_t{n}` (1-based turn).
const STORY_ID: &str = "story-loop-pins";

/// Placeholder endpoint/model — [`FakeTransport`] ignores the URL; the
/// wire format still carries them (D3).
const FAKE_URL: &str = "http://story.test/v1/chat/completions";
const FAKE_MODEL: &str = "story-gm";

/// Generous budgets for the S1-style script; the exhaustion paths are
/// pinned by the dedicated unit tests below (D3).
const GENEROUS: GmBudgets = GmBudgets {
    max_turns: 4,
    max_tool_calls: 8,
};

// --- canned wire-format helpers the driver builders don't cover -----------

/// ONE assistant message carrying TWO tool calls (OpenAI
/// chat-completions-with-tools shape) — the multi-call message the
/// budget/degradation pins need. Each call: `(id, tool name,
/// arguments-as-JSON-STRING)`.
fn two_tool_call_response(calls: [(&'static str, &'static str, &'static str); 2]) -> Value {
    json!({
        "choices": [{
            "message": {
                "content": null,
                "tool_calls": calls
                    .iter()
                    .map(|(id, name, arguments)| json!({
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": arguments },
                    }))
                    .collect::<Vec<_>>(),
            },
        }],
    })
}

/// Collect every `entry_id` from a `rule_fetch_applicable` result
/// (modules[].entries[].entry_id) — the S1/visibility pins assert
/// membership, never ordering.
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
// --- D7: the scripted S1-style story run ------------------------------------

/// The S1-style proof story (D7): TWO GM turns over the REAL wired-turn
/// join (D4) + the REAL MCP rules child (D2). Turn 1 fetches the
/// applicable rules, then reads the gatekeeper's readiness tracker —
/// both pinned against the seeded world (tracker_read's result shape is
/// mcp/common's `{character_id, tracker_id, value, label, kind}` —
/// source wins); turn 2 goes straight to narration. The prompts never
/// name a tool (the GM must choose from the live catalog). Hard pins:
/// tool_trace values, named terminations, EXACTLY 2 chronicle rows per
/// pass with verbatim summary content, turn-2 recall continuity.
/// Narration content is SOFT (D7).
#[tokio::test]
async fn s1_style_story_runs_two_turns_with_pinned_trace_and_join() {
    let (parent, created) = materialize(STORY_ID, "story loop pins");
    let store = created.store.clone();
    seed_story_world(&store);

    // The child opens the store file BEFORE the GM run (the seeded
    // world is committed — durable on return from `seed_story_world`).
    let mut child = McpChild::spawn("rules", &story_store_path(&parent));
    let tools = openai_tools(&child.list_tools());

    // The ONE shared FIFO queue (D3/D4): GM turn 1's three responses,
    // then turn 1's wired responses (summary, tracker), then GM turn
    // 2's narration, then turn 2's wired responses. Ordering contract:
    // the join hook completes turn N's wired turn BEFORE turn N+1's
    // GM loop starts; exhaustion would surface as the named
    // "fake transport exhausted" panic.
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
    let transport = Arc::new(FakeTransport::new(queue));
    let client = test_client(Arc::clone(&transport));

    let journal = story_journal(&parent);
    let registry = story_registry();
    // Join-closure stash: each turn's (pass_id, wired report) for the
    // post-run pins (a plain Vec cannot be moved into per-call futures).
    let stash: Arc<Mutex<Vec<(String, WiredTurnReport)>>> = Arc::new(Mutex::new(Vec::new()));

    let script = vec![
        "The wagon train rolls up to the Cairnhold gate at dusk.".to_string(),
        "The gatekeeper asks what the manifest says.".to_string(),
    ];

    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);
    let run = gm_loop(
        &*transport,
        FAKE_URL,
        FAKE_MODEL,
        &tools,
        GENEROUS,
        &script,
        &mut child,
        |turn_idx, report| {
            let pass_id = pass_id_for(STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            let stash = Arc::clone(&stash_for_loop);
            // Per-call REFERENCE captures (see the unit-pin closures):
            // `async move` must not MOVE the test-scope locals out of
            // the FnMut environment.
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                let wired = join_turn(
                    store_ref,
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
        // from the stash (turn 1 renders the no-tracker marker; turn 2
        // renders turn 1's tracker).
        scene_block_provider(&store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .map(|(_, report)| report.turn.queued.clone())
        }),
    )
    .await;
    child.kill();
    // Run-level pins (D3): exactly one named termination per run.
    assert_eq!(run.termination, Termination::SceneComplete);
    assert_eq!(run.turns.len(), 2, "both script turns ran");

    // Turn 1: the pinned tool sequence (D7 hard pins).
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

    // Narration is SOFT (D7): present, content not pinned.
    assert!(turn1.narration.is_some(), "turn 1 ends on narration");

    // Turn 2: straight to narration — no tool calls.
    let turn2 = &run.turns[1];
    assert_eq!(turn2.termination, Termination::SceneComplete);
    assert!(turn2.tool_trace.is_empty());
    assert!(turn2.degradations.is_empty());
    assert!(turn2.narration.is_some());

    // The D4 join ran once per turn, in order, with unique pass ids.
    let stashed = stash.lock().expect("join stash");
    assert_eq!(stashed.len(), 2);
    assert_eq!(stashed[0].0, "story_loop_pins_t1");
    assert_eq!(stashed[1].0, "story_loop_pins_t2");

    // Wired turn 1: verbatim summary; recall EMPTY (no embeddings
    // existed when turn 1's recall phase ran).
    let wired1 = &stashed[0].1;
    assert_eq!(wired1.turn.summary, summary_text(1), "summary verbatim");
    assert!(
        wired1.recall_items.is_empty(),
        "turn-1 recall is empty: {:?}",
        wired1.recall_items
    );

    // Wired turn 2: recall continuity — turn 1's promoted summary
    // surfaces through the embedding write (D4).
    let wired2 = &stashed[1].1;
    assert_eq!(wired2.turn.summary, summary_text(2), "summary verbatim");
    assert!(
        wired2
            .recall_items
            .iter()
            .any(|item| item.unit_kind == UnitKind::Summary && item.id == "story_loop_pins_t1#0"),
        "turn-2 recall surfaces turn-1's summary: {:?}",
        wired2.recall_items
    );

    // D5 artifacts: EXACTLY 2 chronicle rows per pass; the summary row
    // pins the verbatim text, the tracker row pins the schema-checked
    // tracker fields (whole-payload equality would over-pin the
    // SceneTracker round-trip).
    let artifacts1 =
        collect_turn_artifacts(&store, "story_loop_pins_t1", turn1, wired1).expect("artifacts t1");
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

    let artifacts2 =
        collect_turn_artifacts(&store, "story_loop_pins_t2", turn2, wired2).expect("artifacts t2");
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
            .any(|item| item.unit_kind == UnitKind::Summary && item.id == "story_loop_pins_t1#0"),
        "artifact recall carries the D4 pin: {:?}",
        artifacts2.recall_items
    );
}
// --- D6: the cross-process store-visibility pin ------------------------------

/// The RO MCP child opens the store file BEFORE the harness writes a
/// new rule entry; the child's next `rule_fetch_applicable` MUST show
/// the post-open commit alongside the pack's own rules. Ordering is
/// load-bearing: NO sleep/retry/second-open tricks — if the child does
/// not see post-open commits, this test FAILS and the finding is
/// reported (D6). Synchronous throughout (no wired turn here), so a
/// plain `#[test]` suffices.
#[test]
fn mcp_child_sees_rule_entries_committed_after_spawn() {
    let (parent, created) = materialize(STORY_ID, "visibility pin");
    let store = created.store.clone();

    // Spawn FIRST: the child's read view opens before any harness
    // write below.
    let mut child = McpChild::spawn("rules", &story_store_path(&parent));

    rules::create_entry(
        &store,
        &story_driver::entity_id("rule.check.t2-visibility-pin"),
        &story_driver::entity_id("rule.mod.cairnhold"),
        &json!({
            "label": "T2 visibility pin",
            "question": "Does the child see post-open commits?",
            "procedure": "Query rule_fetch_applicable after the harness commit.",
        }),
        &[],
        rules::Provenance::Campaign,
    )
    .expect("create the visibility pin entry");
    store
        .commit("t2 visibility pin")
        .expect("commit the visibility pin");

    let result = child
        .call_tool("rule_fetch_applicable", json!({}))
        .expect("rule_fetch_applicable succeeds");
    child.kill();

    let entry_ids = fetched_entry_ids(&result);
    assert!(
        entry_ids.contains(&"rule.check.t2-visibility-pin".to_string()),
        "post-open commit is visible to the RO child: {entry_ids:?}"
    );
    assert!(
        entry_ids.contains(&"rule.procedure.cargo-load".to_string()),
        "the pack's own rules are visible: {entry_ids:?}"
    );
}
// --- D3: named-termination + degradation unit pins ---------------------------

/// Tool-budget exhaustion is a NAMED termination: one message with two
/// tool calls, budget 1 ⇒ the first executes, the second is never run,
/// the turn ends ToolBudgetExhausted with NO narration, and the run
/// stops there. The join still runs for the stopped turn (the wired
/// turn consumes the two canned pipeline responses; its result is
/// discarded — only the termination pins matter here).
#[tokio::test]
async fn gm_tool_budget_exhaustion_is_a_named_termination() {
    let (parent, created) = materialize(STORY_ID, "tool budget pin");
    let store = created.store.clone();
    let mut child = McpChild::spawn("rules", &story_store_path(&parent));
    let tools = openai_tools(&child.list_tools());

    let queue = vec![
        two_tool_call_response([
            ("call_a", "rule_fetch_applicable", "{}"),
            ("call_b", "rule_fetch_applicable", "{}"),
        ]),
        wired_responses(1)[0].clone(),
        wired_responses(1)[1].clone(),
    ];
    let transport = Arc::new(FakeTransport::new(queue));
    let client = test_client(Arc::clone(&transport));
    let journal = story_journal(&parent);
    let registry = story_registry();

    let run = gm_loop(
        &*transport,
        FAKE_URL,
        FAKE_MODEL,
        &tools,
        GmBudgets {
            max_turns: 4,
            max_tool_calls: 1,
        },
        &["Open the scene at the gate.".to_string()],
        &mut child,
        |turn_idx, report| {
            let pass_id = pass_id_for(STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            // Per-call REFERENCE captures: `async move` would otherwise
            // MOVE the captured locals out of the FnMut environment
            // (E0382 on the second call). The references point at the
            // test-scope locals, which outlive the awaited future.
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
            }
        },
        // T4 ADJ-1: stashless site — the block renders the no-tracker
        // marker every turn (the tracker surface is not pinned here).
        scene_block_provider(&store, || None::<QueuedTracker>),
    )
    .await;
    child.kill();

    assert_eq!(run.termination, Termination::ToolBudgetExhausted);
    assert_eq!(run.turns.len(), 1, "the run stops at the exhausted turn");
    assert_eq!(
        run.turns[0].termination,
        Termination::ToolBudgetExhausted,
        "the stopped turn carries the same named termination"
    );
    assert_eq!(
        run.turns[0].tool_trace.len(),
        1,
        "the exceeding call was never executed"
    );
    assert!(
        run.turns[0].narration.is_none(),
        "no narration after the stop"
    );
}
/// Turn-budget exhaustion: `max_turns` 1 with a TWO-turn script ⇒ turn
/// 2 never starts (the remaining script is dropped), the run ends
/// TurnBudgetExhausted, and turn 1's own report still carries its
/// normal SceneComplete termination (the run-level and turn-level
/// terminations answer different questions).
#[tokio::test]
async fn gm_turn_budget_drops_remaining_script_turns() {
    let (parent, created) = materialize(STORY_ID, "turn budget pin");
    let store = created.store.clone();
    let mut child = McpChild::spawn("rules", &story_store_path(&parent));
    let tools = openai_tools(&child.list_tools());

    let mut queue = vec![gm_narration_response("The scene opens at the gate.")];
    queue.extend(wired_responses(1));
    let transport = Arc::new(FakeTransport::new(queue));
    let client = test_client(Arc::clone(&transport));
    let journal = story_journal(&parent);
    let registry = story_registry();

    let run = gm_loop(
        &*transport,
        FAKE_URL,
        FAKE_MODEL,
        &tools,
        GmBudgets {
            max_turns: 1,
            max_tool_calls: 8,
        },
        &[
            "Turn one prompt.".to_string(),
            "Turn two prompt (must be dropped).".to_string(),
        ],
        &mut child,
        |turn_idx, report| {
            let pass_id = pass_id_for(STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            // Per-call REFERENCE captures: `async move` would otherwise
            // MOVE the captured locals out of the FnMut environment
            // (E0382 on the second call). The references point at the
            // test-scope locals, which outlive the awaited future.
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
            }
        },
        // T4 ADJ-1: stashless site — the block renders the no-tracker
        // marker every turn (the tracker surface is not pinned here).
        scene_block_provider(&store, || None::<QueuedTracker>),
    )
    .await;
    child.kill();

    assert_eq!(run.termination, Termination::TurnBudgetExhausted);
    assert_eq!(run.turns.len(), 1, "only the first turn started");
    assert_eq!(
        run.turns[0].termination,
        Termination::SceneComplete,
        "the completed turn keeps its own termination"
    );
    assert_eq!(
        run.turns[0].narration.as_deref(),
        Some("The scene opens at the gate.")
    );
}
/// Degradations record WHILE THE LOOP CONTINUES (D3, S6-style): one
/// message with an UNKNOWN tool (valid args — the child is still the
/// authority and answers with the verbatim "unknown MCP tool" McpError)
/// and a KNOWN tool with MALFORMED args (no child call — the driver
/// synthesizes the error text). Both ride back as tool results; the
/// turn still ends on the next narration with SceneComplete —
/// degradation is NOT a termination.
#[tokio::test]
async fn degradations_record_while_the_loop_continues() {
    let (parent, created) = materialize(STORY_ID, "degradation pin");
    let store = created.store.clone();
    let mut child = McpChild::spawn("rules", &story_store_path(&parent));
    let tools = openai_tools(&child.list_tools());

    let mut queue = vec![
        two_tool_call_response([
            ("call_unknown", "no_such_tool", "{}"),
            ("call_malformed", "rule_fetch_applicable", "{not json"),
        ]),
        gm_narration_response(&summary_text(1)),
    ];
    queue.extend(wired_responses(1));
    let transport = Arc::new(FakeTransport::new(queue));
    let client = test_client(Arc::clone(&transport));
    let journal = story_journal(&parent);
    let registry = story_registry();

    let run = gm_loop(
        &*transport,
        FAKE_URL,
        FAKE_MODEL,
        &tools,
        GENEROUS,
        &["Open the scene at the gate.".to_string()],
        &mut child,
        |turn_idx, report| {
            let pass_id = pass_id_for(STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            // Per-call REFERENCE captures: `async move` would otherwise
            // MOVE the captured locals out of the FnMut environment
            // (E0382 on the second call). The references point at the
            // test-scope locals, which outlive the awaited future.
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
            }
        },
        // T4 ADJ-1: stashless site — the block renders the no-tracker
        // marker every turn (the tracker surface is not pinned here).
        scene_block_provider(&store, || None::<QueuedTracker>),
    )
    .await;
    child.kill();

    assert_eq!(run.termination, Termination::SceneComplete);
    assert_eq!(run.turns.len(), 1);
    let turn = &run.turns[0];
    assert_eq!(
        turn.degradations,
        vec![Degradation::UnknownTool, Degradation::MalformedToolArgs],
        "both degradations recorded, in issue order"
    );
    assert_eq!(turn.tool_trace.len(), 2);

    // The unknown tool STILL rides to the child: verbatim McpError.
    assert_eq!(turn.tool_trace[0].tool, "no_such_tool");
    assert!(turn.tool_trace[0].is_error);
    assert_eq!(
        turn.tool_trace[0].result_verbatim, "unknown MCP tool: no_such_tool",
        "the verbatim McpError rides back as the tool result"
    );

    // The malformed call: no child call — the driver synthesizes the
    // error text and the raw argument string rides in the trace.
    assert_eq!(turn.tool_trace[1].tool, "rule_fetch_applicable");
    assert!(turn.tool_trace[1].is_error);
    assert_eq!(
        turn.tool_trace[1].arguments,
        Value::String("{not json".to_string()),
        "the raw argument string is preserved"
    );
    assert!(
        turn.tool_trace[1]
            .result_verbatim
            .starts_with("invalid tool arguments for rule_fetch_applicable:"),
        "the synthesized error text: {}",
        turn.tool_trace[1].result_verbatim
    );

    // The loop CONTINUED to narration.
    assert_eq!(turn.narration, Some(summary_text(1)));
    assert_eq!(turn.termination, Termination::SceneComplete);
}

// --- T4 (0015): the bounded §6.6 scene block ---------------------------------

/// The scene-block harness shared by Pins A/B/D: the S1-style TWO-turn
/// run (the S1 queue shape verbatim) over the FULLY seeded scene-block
/// world — `seed_story_world` + `seed_calendar_day(101)` +
/// `seed_fair_event` (the fair event lands on "today") + the PC/item
/// seed. `mutate` makes the join hook commit ONE extra day-101 event
/// AFTER turn 1's join (Pin B: the mutation lands BETWEEN the turns —
/// turn 1's block predates it, turn 2's block follows it).
async fn run_scene_block_story(label: &str, mutate: bool) -> GmRunReport {
    let (parent, created) = materialize(STORY_ID, label);
    let store = created.store.clone();
    seed_story_world(&store);
    seed_calendar_day(&store, 101);
    seed_fair_event(&store);
    seed_scene_block_world(&store);

    let mut child = McpChild::spawn("rules", &story_store_path(&parent));
    let tools = openai_tools(&child.list_tools());

    // The S1 two-turn queue shape: GM turn 1's three responses, then
    // turn 1's wired responses (summary, tracker), then turn 2's
    // narration, then turn 2's wired responses.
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
    let transport = Arc::new(FakeTransport::new(queue));
    let client = test_client(Arc::clone(&transport));
    let journal = story_journal(&parent);
    let registry = story_registry();
    // Join-closure stash: each turn's (pass_id, wired report) — the
    // provider reads the LATEST entry (turn 1 renders the no-tracker
    // marker; turn 2 renders turn 1's artifact).
    let stash: Arc<Mutex<Vec<(String, WiredTurnReport)>>> = Arc::new(Mutex::new(Vec::new()));
    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);
    let script = vec![
        "The wagon train rolls up to the Cairnhold gate at dusk.".to_string(),
        "The gatekeeper asks what the manifest says.".to_string(),
    ];

    let run = gm_loop(
        &*transport,
        FAKE_URL,
        FAKE_MODEL,
        &tools,
        GENEROUS,
        &script,
        &mut child,
        |turn_idx, report| {
            let pass_id = pass_id_for(STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            let stash = Arc::clone(&stash_for_loop);
            // Per-call REFERENCE captures (the S1 pattern): `async move`
            // must not MOVE the test-scope locals out of the closure.
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                let wired = join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                .map_err(|e| e.to_string())?;
                stash.lock().expect("join stash").push((pass_id, wired));
                if mutate && turn_idx == 0 {
                    // Pin B's mutation: ONE extra event on day 101,
                    // committed AFTER turn 1's join (the seed_fair_event
                    // precedent: live scope anchor + commit before the
                    // next read).
                    create_event(
                        store_ref,
                        &EventRecord {
                            event_id: entity_id("event.story.test-mutation"),
                            scope_anchor: entity_id("scope.town.cairnhold"),
                            scheduled_date: Date::try_from_day_number(101)
                                .expect("day 101 is a valid date"),
                            window_start: None,
                            window_end: None,
                            player_agreed: false,
                            undecided: false,
                            world_event: false,
                            visibility: Visibility::Player,
                            prereqs: Vec::new(),
                            resource_reqs: Vec::new(),
                        },
                    )
                    .expect("create the mutation event");
                    store_ref
                        .commit("t4 scene-block mutation")
                        .expect("commit the mutation event");
                }
                Ok(())
            }
        },
        scene_block_provider(&store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .map(|(_, report)| report.turn.queued.clone())
        }),
    )
    .await;
    child.kill();
    run
}

/// The scene block verbatim (messages[0] content) — the pins assert
/// against THIS string, never the message envelope.
fn scene_block_of(messages: &[Value]) -> String {
    assert_eq!(
        messages[0]["role"],
        json!("system"),
        "the block sits at index 0 as a system message"
    );
    messages[0]["content"]
        .as_str()
        .expect("the block content is a string")
        .to_string()
}

/// Pin A — block content + position (acceptance :152): the block is
/// messages[0] (role system) with the prompt directly below it; turn 1
/// carries the seeded world facts + the no-tracker marker; turn 2
/// carries turn 1's join artifact (proving the tracker section is
/// sourced from join_turn, not a constant); EXACTLY one system message
/// per turn (replace-not-accumulate); transcripts carry NO system entry
/// (flatten invariance, §3.4).
#[tokio::test]
async fn scene_block_pins_content_and_position() {
    let run = run_scene_block_story("scene block pin A", false).await;

    // Run-level: the block changed no scripted outcome.
    assert_eq!(run.termination, Termination::SceneComplete);
    assert_eq!(run.turns.len(), 2, "both script turns ran");

    for (idx, turn) in run.turns.iter().enumerate() {
        assert_eq!(turn.termination, Termination::SceneComplete);
        // POSITION pin: the block is the FIRST message...
        assert_eq!(turn.messages[0]["role"], json!("system"));
        // ...replace-not-accumulate: EXACTLY one system message per turn.
        let system_count = turn
            .messages
            .iter()
            .filter(|m| m["role"] == json!("system"))
            .count();
        assert_eq!(system_count, 1, "exactly one system message in turn {idx}");
        // Flatten invariance: the transcript carries NO block.
        assert!(
            !turn
                .transcript
                .iter()
                .any(|msg| msg.content.contains(SCENE_BLOCK_HEADER)),
            "transcript turn {idx} carries no system block"
        );
    }

    // messages[1] is the user prompt 1 (the block sits directly above
    // the prompt).
    assert_eq!(run.turns[0].messages[1]["role"], json!("user"));
    assert_eq!(
        run.turns[0].messages[1]["content"],
        json!("The wagon train rolls up to the Cairnhold gate at dusk.")
    );

    // Turn-1 block: the seeded world facts + the turn-1 tracker marker.
    let block1 = scene_block_of(&run.turns[0].messages);
    assert!(block1.contains("char.pc.test-wagoner"), "PC id: {block1}");
    assert!(block1.contains("Test Wagoner"), "PC label: {block1}");
    assert!(
        block1.contains("item.owned.hemp-rope-test"),
        "item id: {block1}"
    );
    assert!(block1.contains("day 101"), "calendar day: {block1}");
    assert!(
        block1.contains("event.story.caravan-arrival"),
        "fair event: {block1}"
    );
    assert!(
        block1.contains(SCENE_BLOCK_NO_TRACKER),
        "turn-1 tracker marker: {block1}"
    );

    // Turn-2 block: turn 1's join artifact — the pass id + the tracker
    // time/location strings from the fake wired responses.
    let block2 = scene_block_of(&run.turns[1].messages);
    assert!(
        block2.contains(&pass_id_for(STORY_ID, 1)),
        "turn-1 pass id: {block2}"
    );
    assert!(block2.contains("dusk"), "tracker time: {block2}");
    assert!(block2.contains("the gate"), "tracker location: {block2}");
}

/// Pin B — mutation-proof (Q2 / acceptance "no hardcoded prose"): the
/// join hook commits ONE extra day-101 event AFTER turn 1; turn 1's
/// block (built before the mutation) does NOT contain it, turn 2's
/// block (rebuilt from live state) DOES — and still carries the
/// turn-1 facts (refresh replaces, never resets).
#[tokio::test]
async fn scene_block_is_mutation_proof() {
    let run = run_scene_block_story("scene block pin B", true).await;
    assert_eq!(run.termination, Termination::SceneComplete);

    let block1 = scene_block_of(&run.turns[0].messages);
    let block2 = scene_block_of(&run.turns[1].messages);
    assert!(
        !block1.contains("event.story.test-mutation"),
        "turn 1's block predates the mutation: {block1}"
    );
    assert!(
        block2.contains("event.story.test-mutation"),
        "turn 2's block follows the mutation: {block2}"
    );
    // Refresh replaces, never resets: the turn-1 facts survive.
    assert!(block2.contains("char.pc.test-wagoner"), "PC id: {block2}");
    assert!(
        block2.contains("item.owned.hemp-rope-test"),
        "item id: {block2}"
    );
    assert!(block2.contains("day 101"), "calendar day: {block2}");
}

/// Pin C — degenerate state (boundedness canary): ONLY the shared
/// world seed (no calendar, no PC, no items, no events — the implicit
/// state of every existing runner made explicit). The block still
/// renders at messages[0] with all four fixed markers; the run
/// completes SceneComplete without panic.
#[tokio::test]
async fn scene_block_degenerate_state_renders_the_fixed_markers() {
    let (parent, created) = materialize(STORY_ID, "scene block pin C");
    let store = created.store.clone();
    seed_story_world(&store);

    let mut child = McpChild::spawn("rules", &story_store_path(&parent));
    let tools = openai_tools(&child.list_tools());

    let mut queue = vec![gm_narration_response("The scene opens at the gate.")];
    queue.extend(wired_responses(1));
    let transport = Arc::new(FakeTransport::new(queue));
    let client = test_client(Arc::clone(&transport));
    let journal = story_journal(&parent);
    let registry = story_registry();

    let run = gm_loop(
        &*transport,
        FAKE_URL,
        FAKE_MODEL,
        &tools,
        GENEROUS,
        &["Open the scene at the gate.".to_string()],
        &mut child,
        |turn_idx, report| {
            let pass_id = pass_id_for(STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
            }
        },
        scene_block_provider(&store, || None::<QueuedTracker>),
    )
    .await;
    child.kill();

    assert_eq!(run.termination, Termination::SceneComplete);
    assert_eq!(run.turns.len(), 1);
    let block = scene_block_of(&run.turns[0].messages);
    assert!(
        block.contains(SCENE_BLOCK_NO_DATE),
        "no-date marker: {block}"
    );
    assert!(
        block.contains(SCENE_BLOCK_NO_EVENTS),
        "no-events marker: {block}"
    );
    assert!(block.contains(SCENE_BLOCK_NO_PCS), "no-PCs marker: {block}");
    assert!(
        block.contains(SCENE_BLOCK_NO_TRACKER),
        "turn-1 tracker marker: {block}"
    );
}

/// Pin D — determinism (§5 rule 4): the SAME story run twice (fresh
/// TempParent each) renders BYTE-IDENTICAL per-turn blocks.
#[tokio::test]
async fn scene_block_is_deterministic() {
    let run_a = run_scene_block_story("scene block pin D a", false).await;
    let run_b = run_scene_block_story("scene block pin D b", false).await;
    assert_eq!(run_a.turns.len(), run_b.turns.len());
    for (idx, (turn_a, turn_b)) in run_a.turns.iter().zip(&run_b.turns).enumerate() {
        assert_eq!(
            scene_block_of(&turn_a.messages),
            scene_block_of(&turn_b.messages),
            "turn {idx} blocks byte-identical"
        );
    }
}
