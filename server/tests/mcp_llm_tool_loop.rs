//! Task 0012 T1 — MCP × local-LLM integration tests: the tool-loop
//! scaffolding proof.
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
//! child is located via the upward search with the
//! `ST_MCP_CALENDAR_BIN` override (helper `calendar_bin`) and a
//! MISSING bin FAILS loudly — no silent skip.

#[path = "mcp_llm/mod.rs"]
mod mcp_llm;

use serde_json::{Value, json};

use mcp_llm::{
    BridgeError, ChatRequest, DEFAULT_TURN_BUDGET, LoopOutcome, ScriptedBackend, WireMessage,
    WireRole, WireTool, WireToolCall, WireToolFunction, bridge_catalog, calendar_manager, open_ro,
    probe_live_endpoint, run_tool_loop, seed_calendar,
};
use rmcp::model::Tool;
use serious_tavern::mcp::{McpDomain, ToolListing};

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

/// A scripted assistant turn carrying one `calendar_read_date` call.
fn canned_tool_call_turn(id: &str) -> Value {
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
                                "name": "calendar_read_date",
                                "arguments": "{}"
                            }
                        }
                    ]
                }
            }
        ]
    })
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
        canned_tool_call_turn("call_1"),
        json!({
            "choices": [
                { "message": { "role": "assistant", "content": "date confirmed" } }
            ]
        }),
    ]);

    let manager = calendar_manager(&store_path).await;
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
        canned_tool_call_turn("call_1"),
        canned_tool_call_turn("call_2"),
        canned_tool_call_turn("call_3"),
        canned_tool_call_turn("call_4"),
    ]);

    let manager = calendar_manager(&store_path).await;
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
