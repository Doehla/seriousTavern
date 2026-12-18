//! Task 0012 T1+T2 — MCP × local-LLM integration tests: the tool-loop
//! scaffolding proof and the eight-domain scenario coverage.
//!
//! Pins the suite's invariants (design brief `docs/tasks/0012-notes.md`
//! §9):
//!
//! 1. (a) `scripted_calendar_loop_pins_verbatim` — the e2e proof: a
//!    scripted backend drives `run_tool_loop` against the REAL
//!    `mcp-calendar` child; the `role: "tool"` result text equals the
//!    store truth computed through the direct query surface — parsed
//!    JSON equality is the PRIMARY pin, raw-string equality the
//!    loop-feed check (design 10 risk 3).
//! 2. (b) `turn_budget_exhaustion_is_a_named_outcome` — budget 3 with
//!    4 canned tool-call responses: the budget bounds every loop and
//!    exhaustion is a named `Ok` outcome, never an error.
//! 3. (c) `bridge_maps_listings_to_openai_tools` — the catalog bridge
//!    emits the pinned OpenAI function-tool shape; duplicate names
//!    across domains are loud (`BridgeError::DuplicateTool`).
//! 4. (d) `wire_types_round_trip` — the wire types serialize to the
//!    canonical OpenAI shape (`arguments` as a JSON STRING,
//!    `tool_call_id` on tool messages) and tolerate unknown response
//!    fields (e.g. `finish_reason`).
//! 5. (e) `probe_skips_when_base_url_unset` — the env-injected probe
//!    returns `None` (skip) without touching the network; keeps the
//!    helper off the dead-code gate (design 1/8).
//!
//! Determinism: zero network (the probe test's fake env never reaches
//! `discover_model`), no wall-clock-dependent assertions; the real
//! children are located via the upward search with the
//! `ST_MCP_<KEY>_BIN` overrides (helper `bin_for`) and a MISSING bin
//! FAILS loudly — no silent skip.
//!
//! T2 (0012) extends this binary with the domain coverage the brief
//! demands (design `docs/tasks/0012-notes.md` T2, D1-D8): the shared
//! [`pin_scenario`] harness plus six domain query scenarios
//! (rules/characters/edges/orgs/items/narrative), the lore ERROR-path
//! test (the isError feed's first exercise — the error text rides
//! back verbatim and the loop CONTINUES), and the catalog-bridge test
//! pinning the 15 aggregate names through all eight REAL children on
//! one shared store. Every catalog in T2 is built from a child's
//! REAL listing (never hand-built), so a regressed child fails the
//! pins instead of passing vacuously.
//!
//! T3 (0012) extends this binary with the env-gated live tier (design
//! `docs/tasks/0012-notes.md` T3, D1-D8): eight `live_scenario_*`
//! tests mirroring the T1/T2 scenarios 1:1 (same seeders, tools, args,
//! direct queries) against an OpenAI-compatible endpoint. The gate is
//! [`mcp_llm::live_tier`] — the shipped probe plus an unconditional
//! bounded reachability GET, so the default run (no
//! `ST_LLM_TEST_BASE_URL`) skips with a visible warning BEFORE any
//! I/O, and "endpoint set but down" skips GREEN even on the no-I/O
//! `ST_LLM_TEST_MODEL` path. Assertions are structural only
//! (termination within [`mcp_llm::DEFAULT_TURN_BUDGET`], tool
//! selection, fixture-consistent args, the store-truth verbatim pin
//! correlated via `tool_call_id`), with diagnostics naming
//! model/tool/observed calls — never prose scoring. The live-only code
//! (`LiveBackend`, `live_tier`) is referenced by test functions that
//! ALWAYS compile (the skip is a runtime event), keeping the
//! per-binary dead-code gate quiet with no `#[allow]`.

#[path = "mcp_llm/mod.rs"]
mod mcp_llm;

use std::path::Path;

use serde_json::{Value, json};

use mcp_llm::{
    BridgeError, ChatRequest, DEFAULT_TURN_BUDGET, LiveBackend, LiveEndpoint, LoopOutcome,
    ScriptedBackend, TempStore, ToolCatalog, WireMessage, WireRole, WireTool, WireToolCall,
    WireToolFunction, bridge_catalog, live_tier, manager_for, manager_for_domains, open_ro,
    probe_live_endpoint, run_tool_loop, seed_calendar, seed_characters, seed_edges, seed_items,
    seed_narrative, seed_orgs, seed_rules,
};
use rmcp::model::Tool;
use serious_tavern::mcp::{McpDomain, McpServerManager, ToolListing};

// --- fixtures ------------------------------------------------------------------

/// The object schema the hand-built listings carry (the shape the real
/// calendar child advertises for its no-arg tools — mcp_spawn.rs:194-199).
fn object_schema() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

fn object_schema_map() -> serde_json::Map<String, Value> {
    object_schema()
        .as_object()
        .cloned()
        .expect("schema literal is a JSON object")
}

/// A scripted assistant turn carrying one tool call with the given
/// name + args (generalized from T1's calendar-hardcoded shape; the
/// args ride as the JSON-ENCODED STRING the wire contract requires).
fn canned_tool_call_turn(id: &str, name: &str, args: &Value) -> Value {
    json!({
        "choices": [
            {
                "message": {
                    "role": "assistant",
                    "tool_calls": [
                        {
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": args.to_string()
                            }
                        }
                    ]
                }
            }
        ]
    })
}

/// The scripted FINAL turn: plain content, no tool_calls — the loop
/// completes on it.
fn final_text_turn(text: &str) -> Value {
    json!({
        "choices": [
            { "message": { "role": "assistant", "content": text } }
        ]
    })
}

/// The lore child's not-implemented tool-result text, verbatim: the
/// [`McpError::Query`] Display prefix ("MCP query {tool} failed: ",
/// mcp/common/src/lib.rs:62-64) + the deferral message pinned at
/// mcp/lore/src/main.rs:91-92.
const LORE_QUERY_NOT_IMPLEMENTED: &str = "MCP query lore_query failed: not implemented until the §1.6 visibility/audience wiring lands (name-only catalog entry)";

/// Weak sanity pin shared by the scenario + catalog-bridge tests:
/// every bridged tool carries a non-empty description and an object
/// input schema (the shape rmcp's `Tool.input_schema` passes through
/// the bridge untouched).
fn assert_bridged_tools_sane(tools: &[WireTool]) {
    assert!(!tools.is_empty(), "catalog must not be empty");
    for tool in tools {
        assert!(
            tool.function
                .description
                .as_deref()
                .is_some_and(|d| !d.is_empty()),
            "tool {} must carry a non-empty description",
            tool.function.name
        );
        assert_eq!(
            tool.function.parameters.get("type").and_then(Value::as_str),
            Some("object"),
            "tool {} must carry an object input schema",
            tool.function.name
        );
    }
}

// --- (c) bridge: listings → OpenAI function tools -------------------------------

#[test]
fn bridge_maps_listings_to_openai_tools() {
    let schema = object_schema();
    let listing = ToolListing {
        domain: McpDomain::Calendar,
        tool: Tool::new("known_tool", "a known tool", object_schema_map()),
    };
    let catalog = bridge_catalog(&[listing]).expect("bridge a single listing");
    assert_eq!(catalog.tools.len(), 1);
    assert_eq!(catalog.domain_of("known_tool"), Some(McpDomain::Calendar));
    assert_eq!(catalog.domain_of("nope"), None);

    // The pinned OpenAI function-tool shape (parsed comparison —
    // whitespace-insensitive); the schema passes through UNTOUCHED.
    let serialized = serde_json::to_value(&catalog.tools[0]).expect("serialize WireTool");
    assert_eq!(
        serialized,
        json!({
            "type": "function",
            "function": {
                "name": "known_tool",
                "description": "a known tool",
                "parameters": schema
            }
        })
    );

    // Duplicate names across domains are loud, not silently
    // last-write-wins (the 15 catalog names are globally unique, so
    // this is defensive).
    let first = ToolListing {
        domain: McpDomain::Calendar,
        tool: Tool::new("clash", "first", object_schema_map()),
    };
    let second = ToolListing {
        domain: McpDomain::Rules,
        tool: Tool::new("clash", "second", object_schema_map()),
    };
    let err = bridge_catalog(&[first, second]).expect_err("duplicate names must fail");
    assert!(
        matches!(err, BridgeError::DuplicateTool { ref name, first, second }
            if name == "clash" && first == McpDomain::Calendar && second == McpDomain::Rules),
        "unexpected error: {err}"
    );
    assert!(err.to_string().contains("clash"));
}

// --- (d) wire types: canonical OpenAI shapes, both directions --------------------

#[test]
fn wire_types_round_trip() {
    // Request direction: system + user + assistant(tool_calls) +
    // tool-result, with a tools array — must serialize to the pinned
    // canonical shape (role strings, `arguments` as a JSON STRING,
    // `tool_call_id` on tool messages, `type: "function"`).
    let request = ChatRequest {
        model: "test-model".to_string(),
        messages: vec![
            WireMessage::system("sys"),
            WireMessage::user("usr"),
            WireMessage::assistant_tool_calls(vec![WireToolCall::new(
                "call_9",
                "calendar_read_date",
                "{}",
            )]),
            WireMessage::tool_result("call_9", "{\"day\": 1}"),
        ],
        tools: Some(vec![WireTool {
            kind: "function".to_string(),
            function: WireToolFunction {
                name: "calendar_read_date".to_string(),
                description: Some("reads the date".to_string()),
                parameters: json!({ "type": "object" }),
            },
        }]),
    };
    let serialized = serde_json::to_string(&request).expect("serialize ChatRequest");
    let parsed: Value = serde_json::from_str(&serialized).expect("re-parse");
    assert_eq!(
        parsed,
        json!({
            "model": "test-model",
            "messages": [
                { "role": "system", "content": "sys" },
                { "role": "user", "content": "usr" },
                {
                    "role": "assistant",
                    "tool_calls": [
                        {
                            "id": "call_9",
                            "type": "function",
                            "function": { "name": "calendar_read_date", "arguments": "{}" }
                        }
                    ]
                },
                { "role": "tool", "content": "{\"day\": 1}", "tool_call_id": "call_9" }
            ],
            "tools": [
                {
                    "type": "function",
                    "function": {
                        "name": "calendar_read_date",
                        "description": "reads the date",
                        "parameters": { "type": "object" }
                    }
                }
            ]
        })
    );

    // Response direction: a full OpenAI-shaped literal with unknown
    // extra fields (`id`, `object`, `created`, `finish_reason`,
    // `index`) — serde must tolerate them and decode the consumed
    // fields exactly.
    let raw = json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "created": 12345,
        "model": "test-model",
        "finish_reason": "tool_calls",
        "choices": [
            {
                "index": 0,
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_9",
                            "type": "function",
                            "function": { "name": "calendar_read_date", "arguments": "{}" }
                        }
                    ]
                }
            }
        ]
    });
    let response: mcp_llm::ChatResponse = serde_json::from_value(raw).expect("decode ChatResponse");
    assert_eq!(response.choices.len(), 1);
    let message = &response.choices[0].message;
    assert_eq!(message.role, WireRole::Assistant);
    assert_eq!(message.content, None);
    let calls = message.tool_calls.as_ref().expect("tool_calls decoded");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "call_9");
    assert_eq!(calls[0].kind, "function");
    assert_eq!(calls[0].function.name, "calendar_read_date");
    assert_eq!(calls[0].function.arguments, "{}");
}
// --- (a) e2e proof: scripted loop against the real mcp-calendar child ----------

#[tokio::test]
async fn scripted_calendar_loop_pins_verbatim() {
    let (_tmp, store_path) = seed_calendar("e2e");

    // Compute the store truth FIRST through the direct query surface,
    // the RO connection closed again before the child spawns (the
    // proven pattern: the child is the only connection,
    // mcp_spawn.rs:311-317).
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::calendar::query("calendar_read_date", &ro, &json!({})).expect("direct query")
    };

    // Hand-built listing → catalog (T1 does not need the manager for
    // the catalog; the real child is exercised through dispatch).
    let listing = ToolListing {
        domain: McpDomain::Calendar,
        tool: Tool::new(
            "calendar_read_date",
            "reads the current in-game date",
            object_schema_map(),
        ),
    };
    let catalog = bridge_catalog(&[listing]).expect("bridge");

    // Turn 1: the model calls calendar_read_date with `{}`; turn 2:
    // plain content, no tool_calls → the loop completes.
    let backend = ScriptedBackend::new(vec![
        canned_tool_call_turn("call_1", "calendar_read_date", &json!({})),
        json!({
            "choices": [
                { "message": { "role": "assistant", "content": "date confirmed" } }
            ]
        }),
    ]);

    let manager = manager_for(McpDomain::Calendar, &store_path).await;
    let outcome = run_tool_loop(
        &backend,
        &catalog,
        "test-model",
        "you are a test harness",
        "what is the date?",
        &manager,
        DEFAULT_TURN_BUDGET,
    )
    .await
    .expect("loop completes");

    let (messages, model_turns) = match outcome {
        LoopOutcome::Completed {
            messages,
            model_turns,
        } => (messages, model_turns),
        other => panic!("expected Completed, got {other:?}"),
    };
    assert_eq!(model_turns, 2);
    assert_eq!(backend.requests().len(), 2);

    // The correct tool was offered: the FIRST request carries the
    // calendar_read_date function definition with the schema verbatim.
    let requests = backend.requests();
    let tools = requests[0].tools.as_ref().expect("tools offered");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].function.name, "calendar_read_date");
    assert_eq!(tools[0].function.parameters, object_schema());

    // The dispatched call was well-formed: the right name, parsed
    // arguments == {} (matching the no-arg fixture).
    let assistant = requests[1]
        .messages
        .iter()
        .find(|m| m.role == WireRole::Assistant)
        .expect("assistant turn recorded");
    let calls = assistant.tool_calls.as_ref().expect("tool_calls sent");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "calendar_read_date");
    let parsed_args: Value =
        serde_json::from_str(&calls[0].function.arguments).expect("arguments parse");
    assert_eq!(parsed_args, json!({}));

    // VERBATIM PIN: the tool-result text equals the store truth —
    // parsed JSON equality is the PRIMARY assertion; raw-string
    // equality is the loop-feed check (the child emits
    // `value.to_string()`, mcp/calendar/src/main.rs:110). The pin
    // inspects the SECOND REQUEST's messages — what the loop
    // actually re-sent to the model — not merely the returned
    // final state (a fixed script would complete either way).
    let fed = requests[1]
        .messages
        .iter()
        .find(|m| m.role == WireRole::Tool)
        .expect("tool result fed back in request 2");
    let content = fed.content.as_deref().expect("tool content");
    let parsed: Value = serde_json::from_str(content).expect("tool result is JSON");
    assert_eq!(parsed, direct, "parsed verbatim pin");
    assert_eq!(content, direct.to_string(), "raw verbatim pin");
    assert_eq!(fed.tool_call_id.as_deref(), Some("call_1"));

    // The final message is the assistant's turn-2 content. The manager
    // drops at test end (child teardown through rmcp's Drop chain).
    let last = messages.last().expect("messages");
    assert_eq!(last.role, WireRole::Assistant);
    assert_eq!(last.content.as_deref(), Some("date confirmed"));
}

// --- (b) turn budget: exhaustion is a named Ok outcome --------------------------

#[tokio::test]
async fn turn_budget_exhaustion_is_a_named_outcome() {
    let (_tmp, store_path) = seed_calendar("budget");

    let listing = ToolListing {
        domain: McpDomain::Calendar,
        tool: Tool::new(
            "calendar_read_date",
            "reads the current in-game date",
            object_schema_map(),
        ),
    };
    let catalog = bridge_catalog(&[listing]).expect("bridge");

    // Four canned tool-call turns, budget 3: the 4th response must
    // never be touched — the budget bounds every loop (task doc:113).
    let backend = ScriptedBackend::new(vec![
        canned_tool_call_turn("call_1", "calendar_read_date", &json!({})),
        canned_tool_call_turn("call_2", "calendar_read_date", &json!({})),
        canned_tool_call_turn("call_3", "calendar_read_date", &json!({})),
        canned_tool_call_turn("call_4", "calendar_read_date", &json!({})),
    ]);

    let manager = manager_for(McpDomain::Calendar, &store_path).await;
    let outcome = run_tool_loop(&backend, &catalog, "test-model", "sys", "usr", &manager, 3)
        .await
        .expect("exhaustion is a named outcome, not an error");

    match outcome {
        LoopOutcome::TurnBudgetExhausted {
            messages,
            model_turns,
        } => {
            assert_eq!(model_turns, 3);
            // The loop ends with a tool result (the 3rd dispatch's).
            assert_eq!(messages.last().expect("messages").role, WireRole::Tool);
        }
        other => panic!("expected TurnBudgetExhausted, got {other:?}"),
    }
    assert_eq!(
        backend.requests().len(),
        3,
        "the 4th canned response must be untouched"
    );
}

// --- (e) probe skip contract (keeps the helper off the dead-code gate) ----------

#[tokio::test]
async fn probe_skips_when_base_url_unset() {
    // Fake env closure returning NotPresent for everything (the
    // `env_from` shape, server/tests/llm_client.rs:17-26): zero
    // network, hermetic — pins the skip contract T3 relies on.
    let env =
        |_name: &str| -> Result<String, std::env::VarError> { Err(std::env::VarError::NotPresent) };
    assert!(probe_live_endpoint(&env).await.is_none());

    // Pass-through contract (T3's live tier input): both vars set →
    // the endpoint comes back with the env values verbatim. NO
    // network: with `ST_LLM_TEST_MODEL` present, model discovery
    // (`discover_model`) is skipped entirely.
    let env = |name: &str| -> Result<String, std::env::VarError> {
        match name {
            "ST_LLM_TEST_BASE_URL" => Ok("http://127.0.0.1:9/v1".to_string()),
            "ST_LLM_TEST_MODEL" => Ok("local-model".to_string()),
            _ => Err(std::env::VarError::NotPresent),
        }
    };
    let endpoint = probe_live_endpoint(&env)
        .await
        .expect("endpoint discovered from env");
    assert_eq!(endpoint.base_url, "http://127.0.0.1:9/v1");
    assert_eq!(endpoint.model, "local-model");
}

// --- T2: the shared scenario pin (design D5) ------------------------------------

/// The shared T2 scenario pin: spawn the real child for `domain`,
/// build the catalog from the child's REAL listing (NOT hand-built —
/// a regressed child changes the catalog and fails these pins), drive
/// a scripted two-turn loop, and pin every wire surface against
/// `direct` (the store truth computed through the direct query
/// surface BEFORE the child spawned). Mirrors
/// `scripted_calendar_loop_pins_verbatim` generalized across domains.
///
/// The [`TempStore`] guard moves IN as a parameter so the store file
/// outlives the manager: parameters drop AFTER body locals, so the
/// children die before the file is removed (the T1 declaration-order
/// contract, made structural).
async fn pin_scenario(
    domain: McpDomain,
    tool: &str,
    args: Value,
    direct: Value,
    _tmp: TempStore,
    store_path: &Path,
) {
    let manager = manager_for(domain, store_path).await;

    let listings = manager
        .list_all_tools()
        .await
        .expect("list the child's real tools");
    let catalog = bridge_catalog(&listings).expect("bridge the real listings");
    assert_eq!(
        catalog.domain_of(tool),
        Some(domain),
        "the child must route {tool} to its own domain"
    );

    // Turn 1: the model calls the scenario tool; turn 2: plain
    // content, no tool_calls → the loop completes.
    let backend = ScriptedBackend::new(vec![
        canned_tool_call_turn("call_1", tool, &args),
        final_text_turn("scenario confirmed"),
    ]);

    let outcome = run_tool_loop(
        &backend,
        &catalog,
        "test-model",
        "you are a test harness",
        "run the scenario",
        &manager,
        DEFAULT_TURN_BUDGET,
    )
    .await
    .expect("loop completes");

    let (messages, model_turns) = match outcome {
        LoopOutcome::Completed {
            messages,
            model_turns,
        } => (messages, model_turns),
        other => panic!("expected Completed, got {other:?}"),
    };
    assert_eq!(model_turns, 2);
    assert_eq!(backend.requests().len(), 2);

    // VERBATIM PIN (design 10 risk 3): the tool-result text equals
    // the store truth — parsed JSON equality is the PRIMARY
    // assertion; raw-string equality is the loop-feed check. The pin
    // inspects the SECOND REQUEST's messages — what the loop actually
    // re-sent to the model — not merely the returned final state.
    let requests = backend.requests();
    let fed = requests[1]
        .messages
        .iter()
        .find(|m| m.role == WireRole::Tool)
        .expect("tool result fed back in request 2");
    let content = fed.content.as_deref().expect("tool content");
    let parsed: Value = serde_json::from_str(content).expect("tool result is JSON");
    assert_eq!(parsed, direct, "parsed verbatim pin");
    assert_eq!(content, direct.to_string(), "raw verbatim pin");
    assert_eq!(fed.tool_call_id.as_deref(), Some("call_1"));

    // Final-state pin: the assistant's turn-2 content closes the loop.
    let last = messages.last().expect("messages");
    assert_eq!(last.role, WireRole::Assistant);
    assert_eq!(last.content.as_deref(), Some("scenario confirmed"));
}

// --- T2: the six domain query scenarios (design D5) ------------------------------

#[tokio::test]
async fn scenario_rules_fetch_applicable_pins_verbatim() {
    let (tmp, store_path) = seed_rules("scenario-rules");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::rules::query("rule_fetch_applicable", &ro, &json!({})).expect("direct query")
    };
    pin_scenario(
        McpDomain::Rules,
        "rule_fetch_applicable",
        json!({}),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn scenario_char_query_pins_verbatim() {
    let (tmp, store_path) = seed_characters("scenario-characters");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::characters::query("char_query", &ro, &json!({ "char_id": "char.npc.ada" }))
            .expect("direct query")
    };
    pin_scenario(
        McpDomain::Characters,
        "char_query",
        json!({ "char_id": "char.npc.ada" }),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn scenario_edge_query_pins_verbatim() {
    let (tmp, store_path) = seed_edges("scenario-edges");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::edges::query("edge_query", &ro, &json!({ "from": "char.npc.a" }))
            .expect("direct query")
    };
    pin_scenario(
        McpDomain::Edges,
        "edge_query",
        json!({ "from": "char.npc.a" }),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn scenario_org_query_pins_verbatim() {
    let (tmp, store_path) = seed_orgs("scenario-orgs");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::orgs::query("org_query", &ro, &json!({ "org_id": "org.guild.smiths" }))
            .expect("direct query")
    };
    pin_scenario(
        McpDomain::Orgs,
        "org_query",
        json!({ "org_id": "org.guild.smiths" }),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn scenario_inventory_query_pins_verbatim() {
    let (tmp, store_path) = seed_items("scenario-items");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::items::query(
            "inventory_query",
            &ro,
            &json!({ "catalog_id": "item.catalog.ration" }),
        )
        .expect("direct query")
    };
    pin_scenario(
        McpDomain::Items,
        "inventory_query",
        json!({ "catalog_id": "item.catalog.ration" }),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn scenario_arc_query_pins_verbatim() {
    let (tmp, store_path) = seed_narrative("scenario-narrative");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::narrative::query("arc_query", &ro, &json!({ "id": "arc.main.alpha" }))
            .expect("direct query")
    };
    pin_scenario(
        McpDomain::Narrative,
        "arc_query",
        json!({ "id": "arc.main.alpha" }),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

// --- T2: the catalog bridge across ALL real children (design D6) ------------------

#[tokio::test]
async fn catalog_bridge_pins_the_fifteen_names_through_the_real_children() {
    // ONE shared store for all eight children (the production shape:
    // the manager hands every child the same store path). The
    // calendar fixture stands in — only `list_all_tools` is exercised.
    let (_tmp, store_path) = seed_calendar("catalog-bridge");

    // Deliberate doltlite contention probe: the test-side RO reader
    // stays OPEN across the spawns, pinning that children may open
    // the store concurrently with an existing reader. Dropped (and
    // the children with it) before the temp file is removed.
    let _ro = open_ro(&store_path);

    let domains = [
        McpDomain::Calendar,
        McpDomain::Rules,
        McpDomain::Characters,
        McpDomain::Edges,
        McpDomain::Orgs,
        McpDomain::Items,
        McpDomain::Narrative,
        McpDomain::Lore,
    ];
    let manager = manager_for_domains(&domains, &store_path).await;
    assert_eq!(manager.child_count(), domains.len());

    // The catalog comes from the children's REAL listings — a regressed
    // child (missing/renamed tool) fails the pins below, and the
    // bridge itself is exercised on its multi-domain input.
    let listings = manager
        .list_all_tools()
        .await
        .expect("list all children's tools");
    let catalog = bridge_catalog(&listings).expect("bridge the real listings");

    // Weak sanity pins: every bridged tool carries a description and
    // an object input schema (the schema rides through untouched).
    assert_bridged_tools_sane(&catalog.tools);

    // The 15 names pinned AS A SET: the manager's per-child iteration
    // order is not a contract (no cross-server order pin — design D6),
    // so both sides are sorted before comparison.
    let mut names: Vec<&str> = catalog
        .tools
        .iter()
        .map(|t| t.function.name.as_str())
        .collect();
    names.sort_unstable();
    let mut expected = vec![
        "lore_query",
        "calendar_read_date",
        "event_list_for_day",
        "event_history_query",
        "event_schedule_inspect",
        "rule_fetch_applicable",
        "tracker_read",
        "char_query",
        "edge_query",
        "org_query",
        "inventory_query",
        "arc_query",
        "thread_query",
        "belief_query",
        "rep_query",
    ];
    expected.sort_unstable();
    assert_eq!(names, expected, "the bridged catalog must pin the 15 names");

    // The dispatch map routes every name to its serving domain.
    let mapping = [
        ("lore_query", McpDomain::Lore),
        ("calendar_read_date", McpDomain::Calendar),
        ("event_list_for_day", McpDomain::Calendar),
        ("event_history_query", McpDomain::Calendar),
        ("event_schedule_inspect", McpDomain::Calendar),
        ("rule_fetch_applicable", McpDomain::Rules),
        ("tracker_read", McpDomain::Rules),
        ("char_query", McpDomain::Characters),
        ("edge_query", McpDomain::Edges),
        ("org_query", McpDomain::Orgs),
        ("inventory_query", McpDomain::Items),
        ("arc_query", McpDomain::Narrative),
        ("thread_query", McpDomain::Narrative),
        ("belief_query", McpDomain::Narrative),
        ("rep_query", McpDomain::Narrative),
    ];
    for (name, domain) in mapping {
        assert_eq!(
            catalog.domain_of(name),
            Some(domain),
            "{name} must route to {}",
            domain.key()
        );
    }
    // No hallucinated names: the catalog is exactly the 15 pins.
    assert_eq!(catalog.tools.len(), mapping.len());
}

// --- T2: the lore error path (design D7) -----------------------------------------

#[tokio::test]
async fn scenario_lore_error_rides_back_verbatim_without_aborting() {
    // The lore child has NO query surface yet (name-only catalog
    // entry) — its dispatch returns the deferred McpError. The
    // calendar fixture stands in as the store (lore never reads it).
    let (_tmp, store_path) = seed_calendar("scenario-lore-error");

    let manager = manager_for(McpDomain::Lore, &store_path).await;
    let listings = manager
        .list_all_tools()
        .await
        .expect("list the lore child's real tools");
    let catalog = bridge_catalog(&listings).expect("bridge the real listings");
    assert_eq!(
        catalog.domain_of("lore_query"),
        Some(McpDomain::Lore),
        "the child must route lore_query to its own domain"
    );

    // Turn 1: the model calls lore_query with `{}` — the child errors.
    // Turn 2: plain content. If the error aborted the loop, turn 2
    // would never be issued and the outcome would not be Completed.
    let backend = ScriptedBackend::new(vec![
        canned_tool_call_turn("call_err", "lore_query", &json!({})),
        final_text_turn("error noted"),
    ]);
    let outcome = run_tool_loop(
        &backend,
        &catalog,
        "test-model",
        "you are a test harness",
        "ask the lore keeper",
        &manager,
        DEFAULT_TURN_BUDGET,
    )
    .await
    .expect("loop completes");

    // The error did NOT abort the loop: two model turns, completed.
    let (messages, model_turns) = match outcome {
        LoopOutcome::Completed {
            messages,
            model_turns,
        } => (messages, model_turns),
        other => panic!("expected Completed, got {other:?}"),
    };
    assert_eq!(model_turns, 2);
    assert_eq!(backend.requests().len(), 2);

    // The isError text rides back VERBATIM (the manager's verbatim
    // passthrough + OpenAI tool-error convention — the first exercise
    // of the isError feed path). String equality, not JSON: the text
    // is the McpError Display, not a result envelope.
    let requests = backend.requests();
    let fed = requests[1]
        .messages
        .iter()
        .find(|m| m.role == WireRole::Tool)
        .expect("error text fed back in request 2");
    let content = fed.content.as_deref().expect("tool content");
    assert_eq!(content, LORE_QUERY_NOT_IMPLEMENTED, "verbatim error pin");
    assert_eq!(fed.tool_call_id.as_deref(), Some("call_err"));

    let last = messages.last().expect("messages");
    assert_eq!(last.role, WireRole::Assistant);
    assert_eq!(last.content.as_deref(), Some("error noted"));
}

// --- T3: the live tier — prompt contract + shared harness (design D3-D5) --------

/// The live-tier system prompt (T3 D5): one fixed contract, stated
/// explicitly — small local models follow a pinned behavior better
/// than an open-ended instruction. "exactly once" matters for the
/// lore scenario: an error text can induce retry loops in small
/// models; the prompts steer convergence, the pins tolerate retries.
const LIVE_SYSTEM_PROMPT: &str = "You are a test harness for tool calling. When asked, call the named tool exactly once with the given JSON arguments, then reply done.";

/// The per-scenario user prompt (T3 D5): name the tool and its exact
/// args; require exactly one call, then stop.
fn live_user_prompt(tool: &str, args: &Value) -> String {
    format!("Call {tool} with arguments {args}, then reply done.")
}

/// All assistant tool calls across `messages`, in order — the surface
/// the tool-selection assert scans (D5.2) and the diagnostics name
/// (D5.5).
fn assistant_tool_calls(messages: &[WireMessage]) -> Vec<&WireToolCall> {
    messages
        .iter()
        .filter(|m| m.role == WireRole::Assistant)
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten()
        .collect()
}

/// The diagnostic one-liner every live failure names: the observed
/// calls as `name(id): arguments` (acceptance (c) — a failing run
/// identifies model/tool/args without a re-run).
fn calls_summary(calls: &[&WireToolCall]) -> String {
    calls
        .iter()
        .map(|c| format!("{}({}): {}", c.function.name, c.id, c.function.arguments))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Run one live scenario loop to a NAMED termination (D5.1): the
/// outcome must be `Completed` within [`DEFAULT_TURN_BUDGET`] —
/// `TurnBudgetExhausted` is a named failure with diagnostics (model,
/// tool, observed calls), never a bare panic, never a hang. Returns
/// the final message feed.
async fn complete_live_loop(
    ep: &LiveEndpoint,
    catalog: &ToolCatalog,
    tool: &str,
    args: &Value,
    manager: &McpServerManager,
) -> Vec<WireMessage> {
    let backend = LiveBackend::new(&ep.base_url);
    let outcome = run_tool_loop(
        &backend,
        catalog,
        &ep.model,
        LIVE_SYSTEM_PROMPT,
        &live_user_prompt(tool, args),
        manager,
        DEFAULT_TURN_BUDGET,
    )
    .await;
    match outcome {
        Ok(LoopOutcome::Completed { messages, .. }) => messages,
        Ok(LoopOutcome::TurnBudgetExhausted {
            messages,
            model_turns,
        }) => {
            let summary = calls_summary(&assistant_tool_calls(&messages));
            panic!(
                "model {} did not converge in {model_turns} turns (budget {}): expected tool {tool} with args {args}; observed calls [{}]",
                ep.model, DEFAULT_TURN_BUDGET, summary
            );
        }
        Err(err) => panic!(
            "model {} loop failed on tool {tool} with args {args}: {err}",
            ep.model
        ),
    }
}

/// The shared T3 live pin (design D4): mirrors [`pin_scenario`] with
/// exactly four substitutions — [`LiveBackend`] instead of
/// `ScriptedBackend`, `ep.model` instead of `"test-model"`, the
/// per-scenario explicit prompts (D5) instead of the generic ones, and
/// the turn pin relaxed to `Completed` within
/// [`DEFAULT_TURN_BUDGET`] (a live model's turn count is not fixed).
/// Everything structural is shared: the per-test seeder, the store
/// truth computed through the direct query surface BEFORE the child
/// spawns, the catalog from the child's REAL listing (a regressed
/// child fails the pin, not a hand-built script), the `TempStore`
/// guard passed in (drop-order contract), and the verbatim pin — now
/// correlated via `tool_call_id` instead of inspecting the second
/// request (a live turn count is not fixed).
async fn pin_live_scenario(
    ep: &LiveEndpoint,
    domain: McpDomain,
    tool: &str,
    args: Value,
    direct: Value,
    _tmp: TempStore,
    store_path: &Path,
) {
    let manager = manager_for(domain, store_path).await;

    let listings = manager
        .list_all_tools()
        .await
        .expect("list the child's real tools");
    let catalog = bridge_catalog(&listings).expect("bridge the real listings");
    assert_eq!(
        catalog.domain_of(tool),
        Some(domain),
        "the child must route {tool} to its own domain"
    );

    let messages = complete_live_loop(ep, &catalog, tool, &args, &manager).await;
    let observed = assistant_tool_calls(&messages);
    let summary = calls_summary(&observed);

    // (2) Tool selection (D5.2): some assistant message carries a
    // tool_calls entry for the scenario tool. The model may add
    // chatter; the expected call must exist. The FIRST call by name is
    // the expected one — retries with the same args produce the same
    // result, and the verbatim pin inspects the first correlated
    // tool message (D5 tolerance note).
    let call = match observed.into_iter().find(|c| c.function.name == tool) {
        Some(call) => call,
        None => panic!(
            "model {} never called {tool}: observed calls [{}]",
            ep.model, summary
        ),
    };

    // (3) Fixture-consistent args (D5.3): EXACTLY `{}` for the no-arg
    // tools; the pinned key/value present for the keyed tools. Extra
    // keys are tolerated ONLY because the store-truth pin below is
    // the real guard — the child executes whatever args the model
    // sent, so strictness is self-enforcing.
    let parsed_args: Value = serde_json::from_str(&call.function.arguments).unwrap_or_else(|err| {
        panic!(
            "model {} sent non-JSON arguments for {tool}: {:?} ({err})",
            ep.model, call.function.arguments
        )
    });
    if args.as_object().is_some_and(|m| m.is_empty()) {
        assert_eq!(
            parsed_args,
            json!({}),
            "model {} must call {tool} with exactly {{}}: observed {parsed_args}",
            ep.model
        );
    } else {
        let expected = args.as_object().expect("fixture args are an object");
        for (key, value) in expected {
            assert_eq!(
                parsed_args.get(key),
                Some(value),
                "model {} called {tool} without {key}={value}: observed {parsed_args} (observed calls [{}])",
                ep.model,
                summary
            );
        }
    }

    // (4) Store-truth VERBATIM pin (D5.4), correlated via
    // tool_call_id: the FIRST tool message carrying the expected
    // call's id — the same verbatim contract as T1/T2 (parsed JSON
    // equality PRIMARY, raw-string equality the loop-feed check).
    // Model-independent: the result text is produced by the real
    // child against the real store, not by the model.
    let fed = match messages
        .iter()
        .find(|m| m.role == WireRole::Tool && m.tool_call_id.as_deref() == Some(call.id.as_str()))
    {
        Some(fed) => fed,
        None => panic!(
            "no tool message correlated with call {} (model {}): the loop never fed {tool} back",
            call.id, ep.model
        ),
    };
    let content = fed.content.as_deref().expect("tool content");
    let parsed: Value = serde_json::from_str(content)
        .unwrap_or_else(|err| panic!("tool result for {tool} is not JSON ({err}): {content:?}"));
    assert_eq!(
        parsed, direct,
        "parsed verbatim pin (model {}, tool {})",
        ep.model, tool
    );
    assert_eq!(
        content,
        direct.to_string(),
        "raw verbatim pin (model {}, tool {})",
        ep.model,
        tool
    );
}

// --- T3: the eight live scenarios (design D6) -----------------------------------

#[tokio::test]
async fn live_scenario_calendar_read_date_pins_verbatim() {
    let Some(ep) = live_tier().await else {
        return; // visible skip warning already printed; test PASSES
    };
    let (tmp, store_path) = seed_calendar("live-calendar");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::calendar::query("calendar_read_date", &ro, &json!({})).expect("direct query")
    };
    pin_live_scenario(
        &ep,
        McpDomain::Calendar,
        "calendar_read_date",
        json!({}),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn live_scenario_rules_fetch_applicable_pins_verbatim() {
    let Some(ep) = live_tier().await else {
        return; // visible skip warning already printed; test PASSES
    };
    let (tmp, store_path) = seed_rules("live-rules");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::rules::query("rule_fetch_applicable", &ro, &json!({})).expect("direct query")
    };
    pin_live_scenario(
        &ep,
        McpDomain::Rules,
        "rule_fetch_applicable",
        json!({}),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn live_scenario_char_query_pins_verbatim() {
    let Some(ep) = live_tier().await else {
        return; // visible skip warning already printed; test PASSES
    };
    let (tmp, store_path) = seed_characters("live-characters");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::characters::query("char_query", &ro, &json!({ "char_id": "char.npc.ada" }))
            .expect("direct query")
    };
    pin_live_scenario(
        &ep,
        McpDomain::Characters,
        "char_query",
        json!({ "char_id": "char.npc.ada" }),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn live_scenario_edge_query_pins_verbatim() {
    let Some(ep) = live_tier().await else {
        return; // visible skip warning already printed; test PASSES
    };
    let (tmp, store_path) = seed_edges("live-edges");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::edges::query("edge_query", &ro, &json!({ "from": "char.npc.a" }))
            .expect("direct query")
    };
    pin_live_scenario(
        &ep,
        McpDomain::Edges,
        "edge_query",
        json!({ "from": "char.npc.a" }),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn live_scenario_org_query_pins_verbatim() {
    let Some(ep) = live_tier().await else {
        return; // visible skip warning already printed; test PASSES
    };
    let (tmp, store_path) = seed_orgs("live-orgs");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::orgs::query("org_query", &ro, &json!({ "org_id": "org.guild.smiths" }))
            .expect("direct query")
    };
    pin_live_scenario(
        &ep,
        McpDomain::Orgs,
        "org_query",
        json!({ "org_id": "org.guild.smiths" }),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn live_scenario_inventory_query_pins_verbatim() {
    let Some(ep) = live_tier().await else {
        return; // visible skip warning already printed; test PASSES
    };
    let (tmp, store_path) = seed_items("live-items");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::items::query(
            "inventory_query",
            &ro,
            &json!({ "catalog_id": "item.catalog.ration" }),
        )
        .expect("direct query")
    };
    pin_live_scenario(
        &ep,
        McpDomain::Items,
        "inventory_query",
        json!({ "catalog_id": "item.catalog.ration" }),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn live_scenario_arc_query_pins_verbatim() {
    let Some(ep) = live_tier().await else {
        return; // visible skip warning already printed; test PASSES
    };
    let (tmp, store_path) = seed_narrative("live-narrative");
    let direct = {
        let ro = open_ro(&store_path);
        mcp_common::narrative::query("arc_query", &ro, &json!({ "id": "arc.main.alpha" }))
            .expect("direct query")
    };
    pin_live_scenario(
        &ep,
        McpDomain::Narrative,
        "arc_query",
        json!({ "id": "arc.main.alpha" }),
        direct,
        tmp,
        &store_path,
    )
    .await;
}

#[tokio::test]
async fn live_scenario_lore_error_rides_back_verbatim() {
    let Some(ep) = live_tier().await else {
        return; // visible skip warning already printed; test PASSES
    };
    // The lore child has NO query surface yet (name-only catalog
    // entry) — its dispatch returns the deferred McpError. The
    // calendar fixture stands in as the store (lore never reads it).
    // Standalone like the T2 lore test: the error text is NOT a JSON
    // envelope, so the raw-string pin does not fit the shared harness.
    let (_tmp, store_path) = seed_calendar("live-lore-error");

    let manager = manager_for(McpDomain::Lore, &store_path).await;
    let listings = manager
        .list_all_tools()
        .await
        .expect("list the lore child's real tools");
    let catalog = bridge_catalog(&listings).expect("bridge the real listings");
    assert_eq!(
        catalog.domain_of("lore_query"),
        Some(McpDomain::Lore),
        "the child must route lore_query to its own domain"
    );

    let messages = complete_live_loop(&ep, &catalog, "lore_query", &json!({}), &manager).await;
    let observed = assistant_tool_calls(&messages);
    let call = match observed
        .iter()
        .copied()
        .find(|c| c.function.name == "lore_query")
    {
        Some(call) => call,
        None => panic!(
            "model {} never called lore_query: observed calls [{}]",
            ep.model,
            calls_summary(&observed)
        ),
    };

    // The error text rides back VERBATIM as a raw STRING (the T2 lore
    // test's string-equality pin): the text is the McpError Display,
    // not a result envelope. Child-produced, so still model-
    // independent. Retries tolerated — the FIRST correlated tool
    // message is inspected ("exactly once" in the prompt steers
    // convergence; the pin survives the retries an error can induce).
    let fed = match messages
        .iter()
        .find(|m| m.role == WireRole::Tool && m.tool_call_id.as_deref() == Some(call.id.as_str()))
    {
        Some(fed) => fed,
        None => panic!(
            "no tool message correlated with call {} (model {}): the loop never fed lore_query back",
            call.id, ep.model
        ),
    };
    let content = fed.content.as_deref().expect("tool content");
    assert_eq!(
        content, LORE_QUERY_NOT_IMPLEMENTED,
        "verbatim error pin (model {}): the deferred McpError text must ride back unchanged",
        ep.model
    );
}
