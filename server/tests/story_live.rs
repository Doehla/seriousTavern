//! T6 live-tier plumbing for the story-driven integration tier
//! (task 0013, design D1–D7): the env-gated probe contract, bounded
//! timeouts, the live registry/client wiring, and the S1–S6 story
//! live mirrors.
//! Everything lands test-side in this ONE file — zero product code,
//! zero dependency changes, `story_driver` reused unchanged.
//!
//! Pieces (design refs):
//! - D1: the probe contract — [`ProbeOutcome`] / [`probe_decision`]
//!   (pure, hermetic) + [`live_endpoint`] (the async gate: ONE bounded
//!   `GET {base}/models` serves reachability AND discovery). The gate
//!   runs BEFORE any I/O: with the env vars unset the story tier skips
//!   with a visible warning and every test PASSES (zero network).
//! - D2: probe-contract pins — plain sync `#[test]`s in the default
//!   gate (zero network, zero env).
//! - D3: [`BoundedTransport`] — test-side timeout wrapper over the
//!   product's POST-only [`HttpTransport`] (the product stays
//!   untouched; `HttpTransport::new` has no request timeout by design).
//! - D4: [`live_registry`] — the pipeline-role registry over the live
//!   endpoint, keyless by construction (`api_key_env: None` ⇒ no
//!   `Authorization` header; pinned in D2-5).
//! - D5: the S1 smoke mirror — T2's scripted S1 story over the REAL
//!   endpoint, with SOFT assertions. T4 appended the hard live mirrors
//!   (`s1_cairnhold_gate_live_mirror` / `s2_pass_crossing_live_mirror`);
//!   T5 added the S3/S4 mirrors, T6a the S5 continuity mirror, and
//!   T6b-ii the S6 adversarial mirror + [`MisbehaviorTransport`].
//!
//! Determinism rules: the default gate is wall-clock-free and
//! network-free; only the timeouts are real, and only on the opt-in
//! live path.

mod story_driver;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use serious_tavern::calendar::{Date, Ymd, get_current_day, get_declaration};
use serious_tavern::chronicle::{self, RecordFilter};
use serious_tavern::llm::transport::BoxFuture;
use serious_tavern::llm::{
    ChatMsg, FakeTransport, HttpRequest, HttpResponse, HttpTransport, LlmClient, LlmConfig,
    LlmError, Profile, Registry, Role, Transport, WireFormat,
};
use serious_tavern::memory::UnitKind;
use serious_tavern::pipeline::{WiredTurnReport, valid_pass_id};

use story_driver::{
    GmBudgets, GmMcp, McpChild, StoryMcp, Termination, collect_turn_artifacts, entity_id, env_from,
    gm_loop, join_turn, materialize, openai_tools, pass_id_for, scene_block_provider,
    seed_calendar_day, seed_fair_event, seed_npc_world, seed_story_world, story_journal,
    story_store_path,
};

// --- D1: the probe contract (env vars + pure decision + bounded I/O) ---------

/// Env var: OpenAI-compatible base URL, e.g. `http://127.0.0.1:8080/v1`
/// (required to run the live tier).
const BASE_URL_ENV: &str = "ST_LLM_TEST_BASE_URL";
/// Env var: model id (optional); set ⇒ used verbatim, unset ⇒
/// discovery from `GET {base}/models`.
const MODEL_ENV: &str = "ST_LLM_TEST_MODEL";

/// The skip reason for a missing/blank base URL. The full warning is
/// the 0012 string VERBATIM (`live_endpoint` prefixes
/// "live-LLM tier skipped: ").
const BASE_UNSET_REASON: &str =
    "ST_LLM_TEST_BASE_URL unset — set it to an OpenAI-compatible /v1 endpoint to run";

/// Bounded timeout (seconds) for the discovery/reachability GET (D3).
const PROBE_TIMEOUT_SECS: u64 = 5;
/// Bounded timeout (seconds) for live chat POSTs (D3; the 0012 value).
const LIVE_CHAT_TIMEOUT_SECS: u64 = 120;

/// The pure probe decision (D1): no I/O, no `std::env` — the env is
/// INJECTED as a map, so the pins run as plain sync `#[test]`s.
#[derive(Debug)]
enum ProbeOutcome {
    /// Run the live tier against this endpoint; `model: None` means
    /// discovery is deferred to the I/O phase.
    Run {
        base_url: String,
        model: Option<String>,
    },
    /// Skip the tier; the reason is surfaced verbatim in the warning.
    Skip { reason: String },
}

/// The pure decision layer (D1 policy): base url missing or
/// blank-after-trim ⇒ [`ProbeOutcome::Skip`] (the reason names the
/// variable); model present-and-non-blank ⇒ [`ProbeOutcome::Run`] with
/// the TRIMMED value verbatim; model absent/blank ⇒ `Run { model:
/// None }` (discovery is the I/O phase's job — the decision itself
/// never touches the network).
fn probe_decision(env: &BTreeMap<String, String>) -> ProbeOutcome {
    let base_url = match env.get(BASE_URL_ENV) {
        Some(value) if !value.trim().is_empty() => value.trim().to_string(),
        _ => {
            return ProbeOutcome::Skip {
                reason: BASE_UNSET_REASON.to_string(),
            };
        }
    };
    let model = match env.get(MODEL_ENV) {
        Some(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
        _ => None,
    };
    ProbeOutcome::Run { base_url, model }
}

/// A discovered live endpoint (the live tier's input).
struct LiveEndpoint {
    base_url: String,
    model: String,
}

/// The live tier's gate (D1): `None` means "skip", signalled by a
/// visible [`eprintln`] warning — the caller does the runtime skip:
///
/// ```ignore
/// let Some(ep) = live_endpoint().await else {
///     return; // warning already printed; the test PASSES
/// };
/// ```
///
/// This is the skip-before-any-I/O path: with the vars unset it does
/// exactly one env-map build + the pure decision + the warning. On
/// `Run` it issues ONE bounded `GET {base}/models` (reqwest directly —
/// `HttpTransport` is POST-only) serving reachability AND discovery in
/// one request; model = the provided one, else the first `data[].id`.
/// An endpoint WITHOUT `GET /models` skips with a visible named reason
/// — never silent (risk R3). Post-probe endpoint death is a FAILURE,
/// not a skip — only pre-I/O conditions skip (mirrors 0012).
async fn live_endpoint() -> Option<LiveEndpoint> {
    // Raw values — trimming is the pure function's policy.
    let mut env = BTreeMap::new();
    for name in [BASE_URL_ENV, MODEL_ENV] {
        if let Ok(value) = std::env::var(name) {
            env.insert((*name).to_string(), value);
        }
    }
    let ProbeOutcome::Run { base_url, model } = probe_decision(&env) else {
        // The Skip arm is the only other variant; re-derive its reason
        // for the warning (the decision is pure — recomputing is free).
        let ProbeOutcome::Skip { reason } = probe_decision(&env) else {
            unreachable!("probe_decision is exhaustive")
        };
        eprintln!("live-LLM tier skipped: {reason}");
        return None;
    };

    // ONE bounded GET {base}/models: reachability AND discovery.
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(PROBE_TIMEOUT_SECS))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            eprintln!("live-LLM tier skipped: probe client failed: {err}");
            return None;
        }
    };
    let response = match client.get(&url).send().await {
        Ok(response) => response,
        Err(err) => {
            eprintln!("live-LLM tier skipped: GET {url} failed: {err}");
            return None;
        }
    };
    if !response.status().is_success() {
        eprintln!(
            "live-LLM tier skipped: GET {url} returned {}",
            response.status()
        );
        return None;
    }

    // Model resolution (D1-4): the provided one verbatim, else the
    // first `data[].id` (0012's `discover_model` shape). The body is
    // decoded ONLY when discovery is needed — a model-set run uses the
    // GET purely for reachability (risk R3).
    let model = match model {
        Some(model) => model,
        None => {
            let value: Value = match response.json().await {
                Ok(value) => value,
                Err(err) => {
                    eprintln!("live-LLM tier skipped: GET {url} body did not decode: {err}");
                    return None;
                }
            };
            match value
                .get("data")
                .and_then(Value::as_array)
                .and_then(|data| data.first())
                .and_then(|entry| entry.get("id"))
                .and_then(Value::as_str)
            {
                Some(id) => id.to_string(),
                None => {
                    eprintln!("live-LLM tier skipped: GET {url} carried no data[].id");
                    return None;
                }
            }
        }
    };
    Some(LiveEndpoint { base_url, model })
}

// --- D2: probe-contract pins (hermetic; run in the default gate) --------------

/// Pin 1 (D2-1): empty env ⇒ Skip, reason names the variable (the
/// 0012 `probe_skips_when_base_url_unset` mirror).
#[test]
fn probe_decision_skips_when_base_url_unset() {
    let env = BTreeMap::new();
    match probe_decision(&env) {
        ProbeOutcome::Skip { reason } => {
            // NIT-3 (T4/D7): pin the FULL 0012 warning string VERBATIM
            // — the em dash (U+2014) is part of the contract, pinned as
            // a LITERAL (not via `BASE_UNSET_REASON`, which the warning
            // re-derives from). A drift in either string fails here,
            // loudly. The original contains-assertion stays below.
            assert_eq!(
                reason,
                "ST_LLM_TEST_BASE_URL unset — set it to an OpenAI-compatible /v1 endpoint to run",
                "the 0012 skip string VERBATIM (em dash U+2014 included)"
            );
            assert!(
                reason.contains(BASE_URL_ENV),
                "skip reason names the variable: {reason}"
            );
        }
        other => panic!("expected Skip for unset base url, got {other:?}"),
    }
}

/// Pin 2 (D2-2): whitespace-only base url ⇒ Skip (pins the trim
/// policy).
#[test]
fn probe_decision_skips_when_base_url_blank() {
    let mut env = BTreeMap::new();
    env.insert(BASE_URL_ENV.to_string(), "   ".to_string());
    match probe_decision(&env) {
        ProbeOutcome::Skip { reason } => assert!(
            reason.contains(BASE_URL_ENV),
            "skip reason names the variable: {reason}"
        ),
        other => panic!("expected Skip for blank base url, got {other:?}"),
    }
}

/// Pin 3 (D2-3): both vars set ⇒ Run with base + model TRIMMED
/// verbatim — a model-set run does zero discovery I/O in the decision
/// layer.
#[test]
fn probe_decision_runs_with_model_verbatim() {
    let mut env = BTreeMap::new();
    env.insert(
        BASE_URL_ENV.to_string(),
        " http://live.test/v1 ".to_string(),
    );
    env.insert(MODEL_ENV.to_string(), " live-model ".to_string());
    match probe_decision(&env) {
        ProbeOutcome::Run { base_url, model } => {
            assert_eq!(base_url, "http://live.test/v1");
            assert_eq!(model.as_deref(), Some("live-model"));
        }
        other => panic!("expected Run with model set, got {other:?}"),
    }
}

/// Pin 4 (D2-4): base set, model unset ⇒ `Run { model: None }` —
/// discovery is the I/O phase's job; the pure layer stays network-free.
#[test]
fn probe_decision_runs_without_model_triggers_discovery() {
    let mut env = BTreeMap::new();
    env.insert(BASE_URL_ENV.to_string(), "http://live.test/v1".to_string());
    match probe_decision(&env) {
        ProbeOutcome::Run { base_url, model } => {
            assert_eq!(base_url, "http://live.test/v1");
            assert_eq!(model, None, "unset model defers discovery");
        }
        other => panic!("expected Run without model, got {other:?}"),
    }
}

/// Pin 5 (D2-5): the live registry + client wiring is KEYLESS and
/// URLs from the registry — hermetically over a [`FakeTransport`]:
/// the recorded request has NO `Authorization` header and URL ==
/// `{base}/chat/completions`. (The `resolve_key` policy itself is
/// pinned by the 0004 client tests.) Plain sync `#[test]` (D2): the
/// async `chat()` round-trip is driven on a minimal current-thread
/// runtime — zero network, zero env, zero new deps.
#[test]
fn live_client_is_keyless_and_urls_from_registry() {
    let fake = Arc::new(FakeTransport::new(vec![json!({
        "choices": [{ "message": { "content": "ok" } }]
    })]));
    // Clone WITHOUT expected-type pressure (the generic `Arc::clone`
    // call site would otherwise infer the trait object and demand
    // `&Arc<dyn Transport>`); the unsize coercion happens at the
    // direct argument site below (T2's `test_client` pattern). `fake`
    // stays for the recorded-request pin.
    let transport = Arc::clone(&fake);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("build current-thread runtime");
    let reply = runtime.block_on(async {
        let client = LlmClient::with_env(
            env_from(&[]),
            live_registry("http://live.test/v1", "live-model"),
            transport,
        );
        client
            .chat(Role::Summarization, &[ChatMsg::user("ping")])
            .await
            .expect("keyless chat round-trips through the fake")
    });
    assert_eq!(reply, "ok");
    let requests = fake.requests();
    assert_eq!(requests.len(), 1, "exactly one request recorded");
    let request = &requests[0];
    // NIT-3 (T4/D7): the keyless pin is CASE-INSENSITIVE — a proxy or
    // future transport adding `authorization` (any casing) must fail
    // this pin, not slip past an exact-case comparison.
    assert!(
        request
            .headers
            .iter()
            .all(|(name, _)| !name.eq_ignore_ascii_case("authorization")),
        "keyless endpoint sends no auth header: {:?}",
        request.headers.iter().map(|(n, _)| n).collect::<Vec<_>>()
    );
    assert_eq!(request.url, "http://live.test/v1/chat/completions");
}

// --- D3: BoundedTransport (test-side timeout wrapper) -------------------------

/// Test-side timeout wrapper over the product's [`HttpTransport`]
/// (which has no request timeout — the policy is deferred to the live
/// wiring, and the product stays untouched). Worst case per test =
/// turn budget × the timeout; mid-run transport failure surfaces as
/// the named `LlmError::Transport` (gm_loop's panic contract, T2).
struct BoundedTransport {
    inner: HttpTransport,
    timeout: Duration,
}

impl BoundedTransport {
    fn new(inner: HttpTransport, timeout_secs: u64) -> Self {
        Self {
            inner,
            timeout: Duration::from_secs(timeout_secs),
        }
    }
}

impl Transport for BoundedTransport {
    fn post(&self, req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, LlmError>> {
        Box::pin(async move {
            match tokio::time::timeout(self.timeout, self.inner.post(req)).await {
                Ok(result) => result,
                Err(_) => Err(LlmError::Transport(std::io::Error::other(
                    "live request timed out",
                ))),
            }
        })
    }
}

// --- D4: live registry + client wiring (pipeline roles) -----------------------

/// The live registry (D4): mirrors [`story_driver`]'s `story_registry`
/// exactly (profile "p" wired to `Role::Summarization` +
/// `Role::SceneTracker`, `WireFormat::Chat`, empty fallback) with two
/// differences: the endpoint is the live one, and `api_key_env: None`
/// — keyless by construction (`resolve_key` ⇒ `None` ⇒ no auth
/// header; pinned in D2-5). The env-extension point (`ST_LLM_TEST_API_KEY`)
/// is recorded, not built: v1 ships keyless only, per the ticket.
fn live_registry(base_url: &str, model: &str) -> Arc<Registry> {
    let mut config = LlmConfig::default();
    config.profiles.insert(
        "p".to_string(),
        Profile {
            base_url: base_url.to_string(),
            model: model.to_string(),
            format: WireFormat::Chat,
            api_key_env: None,
            source: None,
            fallback: vec![],
            params: None,
        },
    );
    config.roles.insert(Role::Summarization, "p".to_string());
    config.roles.insert(Role::SceneTracker, "p".to_string());
    Arc::new(Registry::new(config).expect("live registry"))
}

// --- D5: the S1 smoke story live mirror (the gated live test) -----------------

/// The story id (D5): `story-smoke-s1` passes `validate_story_name`;
/// pass ids derive as `story_smoke_s1_t{n}` (1-based turn) via
/// `pass_id_for` — the two id vocabularies stay distinct.
const STORY_ID: &str = "story-smoke-s1";

/// Generous budgets (D5): the value T2's `story_loop.rs` uses (the
/// const lives there, not in the driver — redefined here per D6).
const GENEROUS: GmBudgets = GmBudgets {
    max_turns: 4,
    max_tool_calls: 8,
};

/// One recorded join outcome for the smoke run (D5): the wired report
/// on success, or the degradation reason when the strict schema
/// missed (best-effort seam — recorded, never propagated). A named
/// struct keeps the stash type simple (clippy `type_complexity`).
struct JoinRecord {
    pass_id: String,
    wired: Option<WiredTurnReport>,
    degraded: Option<String>,
}

/// The S1 smoke mirror (D5): T2's scripted S1 story over the REAL
/// endpoint — the probe gates BEFORE any I/O, then the same
/// materialize → seed → child → `gm_loop` flow with the live
/// transport/client/registry substituted. The join is BEST-EFFORT: a
/// live tracker output that misses the strict schema is a real-world
/// outcome, recorded + warned into the stash, never propagated (T4+
/// tightens this seam once an endpoint/model is frozen). SOFT
/// assertions only (T4 owns the hard live pins): named termination +
/// ≥1 script turn ran + ≥1 turn narrated; tool traces / chronicle
/// rows / recall items are collected and `eprintln!`-summarized, not
/// asserted. Journal: the constant `"t0"` clock keeps even the live
/// tier wall-clock-free (only the timeouts are real).
#[tokio::test]
async fn s1_smoke_story_runs_live() {
    // THE gate (D5, load-bearing): probe FIRST — before ANY
    // materialize/spawn/I-O. With the vars unset this is one env-map
    // build + the pure decision + the warning, and the test PASSES.
    let Some(ep) = live_endpoint().await else {
        return;
    };

    let (parent, created) = materialize(STORY_ID, "story smoke s1");
    let store = created.store.clone();
    seed_story_world(&store);

    // The child opens the store file BEFORE the GM run (the seeded
    // world is committed — durable on return from `seed_story_world`).
    let mut child = McpChild::spawn("rules", &story_store_path(&parent));
    let tools = openai_tools(&child.list_tools());

    // D3/D4: TWO independent bounded transports (no FIFO coupling
    // exists live) — gm_loop borrows one, the LlmClient owns the
    // other; keyless empty env because the registry is keyless.
    let gm_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let client_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let registry = live_registry(&ep.base_url, &ep.model);
    let client = LlmClient::with_env(
        env_from(&[]),
        Arc::clone(&registry),
        Arc::new(client_transport),
    );
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));

    let journal = story_journal(&parent);

    // Best-effort join stash (D5): one JoinRecord per turn — a plain
    // Vec cannot be moved into per-call futures.
    let stash: Arc<Mutex<Vec<JoinRecord>>> = Arc::new(Mutex::new(Vec::new()));

    // T2's S1 script prompts, VERBATIM (prompts never name the tool).
    let script = vec![
        "The wagon train rolls up to the Cairnhold gate at dusk.".to_string(),
        "The gatekeeper asks what the manifest says.".to_string(),
    ];

    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);
    let run = gm_loop(
        &gm_transport,
        &url,
        &ep.model,
        &tools,
        GENEROUS,
        &script,
        &mut child,
        |turn_idx, report| {
            let pass_id = pass_id_for(STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            let stash = Arc::clone(&stash_for_loop);
            // Per-call REFERENCE captures (T2 pattern): `async move`
            // must not MOVE the test-scope locals out of the closure.
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                match join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                {
                    Ok(wired) => {
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: Some(wired),
                            degraded: None,
                        });
                        Ok(())
                    }
                    Err(err) => {
                        // Best-effort (D5): warn + RECORD, never
                        // propagate — gm_loop panics on join Err.
                        let message = err.to_string();
                        eprintln!("live join degraded after turn {}: {message}", turn_idx + 1);
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: None,
                            degraded: Some(message),
                        });
                        Ok(())
                    }
                }
            }
        },
        // T4: the scene-block provider reads the LATEST join artifact
        // from the stash (degraded joins render the no-tracker marker).
        scene_block_provider(&store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .and_then(|j| j.wired.as_ref().map(|w| w.turn.queued.clone()))
        }),
    )
    .await;
    child.kill();

    // --- visibility + SOFT assertions (the T3 smoke bar) --------------------

    // Named termination (the acceptance bar): GmRunReport guarantees
    // exactly one named termination per run (driver D3) — surface it.
    eprintln!(
        "live smoke terminated: {:?} (endpoint {}, model {})",
        run.termination, ep.base_url, ep.model
    );
    assert!(
        !run.turns.is_empty(),
        "at least one script turn ran (termination {:?})",
        run.termination
    );
    assert!(
        run.turns.iter().any(|turn| turn.narration.is_some()),
        "at least one turn narrated — a silent endpoint is misconfigured, not soft"
    );

    // Tool traces / terminations / degradations per turn: collected,
    // NOT asserted (the live model may or may not consult the rule).
    for (idx, turn) in run.turns.iter().enumerate() {
        let tools_used: Vec<&str> = turn
            .tool_trace
            .iter()
            .map(|entry| entry.tool.as_str())
            .collect();
        eprintln!(
            "live smoke turn {}: termination={:?} narration={} tools={:?} degradations={:?}",
            idx + 1,
            turn.termination,
            turn.narration.is_some(),
            tools_used,
            turn.degradations,
        );
    }

    // Join outcomes + recall items: collected into the stash, NOT
    // asserted (the wired join may degrade live).
    let stashed = stash.lock().expect("join stash");
    for record in stashed.iter() {
        match &record.wired {
            Some(wired) => eprintln!(
                "live smoke join {}: summary={:?} recall_items={}",
                record.pass_id,
                wired.turn.summary,
                wired.recall_items.len()
            ),
            None => eprintln!(
                "live smoke join {}: degraded — {}",
                record.pass_id,
                record.degraded.as_deref().unwrap_or("unknown")
            ),
        }
    }

    // Chronicle rows: collected, NOT asserted.
    if let Ok(rows) = chronicle::query(&store, &RecordFilter::default(), None) {
        let mut per_pass: BTreeMap<&str, usize> = BTreeMap::new();
        for row in &rows {
            *per_pass.entry(row.pass_id.as_str()).or_insert(0) += 1;
        }
        eprintln!("live smoke chronicle rows per pass: {per_pass:?}");
    }
}

// --- T4: the S1+S2 live mirrors (hard live pins, D4) --------------------------

/// The frozen `lore_query` not-implemented error, caller-visible
/// VERBATIM — the same contract pin as story_scripts.rs (per-binary
/// duplication is the established pattern). CONTRACT pin (D3, R-T4-2):
/// the §1.6 implementation INTENTIONALLY breaks it — the re-pin is one
/// line each (scripted + this mirror), never a bug.
const LORE_QUERY_NOT_IMPLEMENTED: &str = "MCP query lore_query failed: not implemented until the §1.6 visibility/audience wiring lands (name-only catalog entry)";

/// The T4 mirror story ids (D4): kebab-case (pass `validate_story_name`);
/// pass ids derive snake_case via `pass_id_for` — the two grammars stay
/// distinct (the scripted tier pins the derivation).
const S1_STORY_ID: &str = "story-cairnhold-gate";
/// The T4 S2 mirror story id (D4).
const S2_STORY_ID: &str = "story-pass-crossing";

/// The T4 S1 situation prompts (verbatim — prompts name the SITUATION,
/// never a tool; the GM chooses from the live catalog).
const S1_PROMPTS: [&str; 2] = [
    "The wagon train rolls up to the Cairnhold gate at dusk; the gate-keeper wants to know whether the manifest may pass as written.",
    "The gate-keeper asks what the ledger says about the train's readiness.",
];
/// The T4 S2 situation prompt (verbatim — names the SITUATION, never a
/// tool).
const S2_PROMPT: &str = "A caravan master asks whether the old pass road can be crossed before spring; the gate-keeper consults what the town records truly know about the pass.";

/// Collect every `entry_id` from a `rule_fetch_applicable` result —
/// LOCAL copy of story_loop.rs's private parse (D5: deliberate
/// duplication; the scripted tier keeps its own copy too).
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

/// The S1 live mirror (T4/D4): the `story-cairnhold-gate` scripted
/// story over the REAL endpoint. The probe gates BEFORE any I/O (skip
/// ⇒ visible warning + PASS). HARD pins: named termination
/// SceneComplete; `rule_fetch_applicable` consulted (≥1 call, every
/// call `!is_error`, the pack's cargo-load procedure contained);
/// model-independent invariants (pass-id derivation; one join record
/// per turn with the derived id; every non-degraded join wrote EXACTLY
/// 2 chronicle rows — summary row == the wired summary VERBATIM,
/// tracker row rtype; turn-1 recall empty + turn-2 recall continuity).
/// SOFT (warn-only): `tracker_read` consultation; prose tokens. The
/// join stays BEST-EFFORT (the D5 pattern): a degraded join warns and
/// skips that turn's artifact pins — never propagates.
#[tokio::test]
async fn s1_cairnhold_gate_live_mirror() {
    // THE gate (D1/D5, load-bearing): probe FIRST — before ANY
    // materialize/spawn/I/O. Vars unset ⇒ one env-map build + the pure
    // decision + the warning, and the test PASSES.
    let Some(ep) = live_endpoint().await else {
        return;
    };

    let (parent, created) = materialize(S1_STORY_ID, "story cairnhold gate live");
    let store = created.store.clone();
    seed_story_world(&store);

    // The child opens the store file AFTER the seeds commit (the T2
    // ordering contract: the seeded world is durable on return).
    let mut child = McpChild::spawn("rules", &story_store_path(&parent));
    let tools = openai_tools(&child.list_tools());

    // D3/D4 wiring (the smoke pattern, reused as-is): TWO independent
    // bounded transports, keyless empty env, URL from the endpoint.
    let gm_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let client_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let registry = live_registry(&ep.base_url, &ep.model);
    let client = LlmClient::with_env(
        env_from(&[]),
        Arc::clone(&registry),
        Arc::new(client_transport),
    );
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let journal = story_journal(&parent);

    // Best-effort join stash (D5 pattern): one JoinRecord per turn.
    let stash: Arc<Mutex<Vec<JoinRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);

    let script: Vec<String> = S1_PROMPTS.iter().map(|prompt| prompt.to_string()).collect();
    let run = gm_loop(
        &gm_transport,
        &url,
        &ep.model,
        &tools,
        GENEROUS,
        &script,
        &mut child,
        |turn_idx, report| {
            let pass_id = pass_id_for(S1_STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            let stash = Arc::clone(&stash_for_loop);
            // Per-call REFERENCE captures (T2/T3 pattern).
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                match join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                {
                    Ok(wired) => {
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: Some(wired),
                            degraded: None,
                        });
                        Ok(())
                    }
                    Err(err) => {
                        // Best-effort (D5): warn + RECORD, never
                        // propagate — gm_loop panics on join Err.
                        let message = err.to_string();
                        eprintln!("live join degraded after turn {}: {message}", turn_idx + 1);
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: None,
                            degraded: Some(message),
                        });
                        Ok(())
                    }
                }
            }
        },
        // T4: the scene-block provider reads the LATEST join artifact
        // from the stash (degraded joins render the no-tracker marker).
        scene_block_provider(&store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .and_then(|j| j.wired.as_ref().map(|w| w.turn.queued.clone()))
        }),
    )
    .await;
    child.kill();

    eprintln!(
        "live S1 mirror terminated: {:?} (endpoint {}, model {})",
        run.termination, ep.base_url, ep.model
    );

    // --- HARD pins (T4/D4) --------------------------------------------------

    // Named termination: every script turn finished on narration.
    assert_eq!(
        run.termination,
        Termination::SceneComplete,
        "the run ends named (a budget exhaustion live is a finding)"
    );
    assert_eq!(run.turns.len(), script.len(), "both script turns ran");

    // Pass-id derivation stays valid live (model-independent).
    for idx in 0..run.turns.len() {
        let pass_id = pass_id_for(S1_STORY_ID, idx + 1);
        assert!(
            valid_pass_id(&pass_id),
            "derived pass id is valid: {pass_id}"
        );
    }

    // rule_fetch_applicable (HARD): consulted at least once; EVERY call
    // succeeded and contained the pack's cargo-load procedure.
    let mut fetch_calls = 0usize;
    for turn in &run.turns {
        for entry in &turn.tool_trace {
            if entry.tool != "rule_fetch_applicable" {
                continue;
            }
            fetch_calls += 1;
            assert!(
                !entry.is_error,
                "rule_fetch_applicable succeeded: {}",
                entry.result_verbatim
            );
            let entry_ids = fetched_entry_ids(&entry.result_verbatim);
            assert!(
                entry_ids.iter().any(|id| id == "rule.procedure.cargo-load"),
                "fetched rules include the pack procedure: {entry_ids:?}"
            );
        }
    }
    assert!(fetch_calls > 0, "the live GM consulted the rules child");

    // tracker_read (SOFT): warn-if-absent — the live GM may reach the
    // tracker through another route or not at all.
    let tracker_consulted = run.turns.iter().any(|turn| {
        turn.tool_trace
            .iter()
            .any(|entry| entry.tool == "tracker_read")
    });
    if !tracker_consulted {
        eprintln!("live S1 SOFT: tracker_read never consulted (warn-only)");
    }

    // Prose tokens (SOFT): ≥1 of gate/manifest/wagon in the narration,
    // case-insensitive — warn-only (the token set is heuristic).
    let narration: String = run
        .turns
        .iter()
        .filter_map(|turn| turn.narration.as_deref())
        .collect::<Vec<_>>()
        .join(" ");
    let lowered = narration.to_lowercase();
    let tokens = ["gate", "manifest", "wagon"];
    if !tokens.iter().any(|&token| lowered.contains(token)) {
        eprintln!("live S1 SOFT: no prose token in narration: {narration:?}");
    }

    // Join records + artifacts (HARD, model-independent): one record
    // per turn with the derived pass id; every non-degraded join wrote
    // EXACTLY 2 chronicle rows — summary row == the wired summary
    // VERBATIM (live summaries are model output: pin fidelity, not a
    // frozen string), tracker row rtype only (content is live output).
    let stashed = stash.lock().expect("join stash");
    assert_eq!(stashed.len(), run.turns.len(), "one join record per turn");
    for (idx, (turn, record)) in run.turns.iter().zip(stashed.iter()).enumerate() {
        assert_eq!(record.pass_id, pass_id_for(S1_STORY_ID, idx + 1));
        let Some(wired) = &record.wired else {
            eprintln!(
                "live S1 turn {}: join degraded — artifact pins skipped ({})",
                idx + 1,
                record.degraded.as_deref().unwrap_or("unknown")
            );
            continue;
        };
        let artifacts =
            collect_turn_artifacts(&store, &record.pass_id, turn, wired).expect("artifacts");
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
            json!(wired.turn.summary),
            "summary row carries the wired summary verbatim"
        );
        let tracker_row = artifacts
            .chronicle_rows
            .iter()
            .find(|row| row.step_seq == 1)
            .expect("tracker row");
        assert_eq!(tracker_row.rtype, "scene_tracker");
    }

    // Recall shape (HARD, model-independent; only where the joins
    // succeeded): turn 1's recall is EMPTY; turn 2's recall surfaces
    // turn 1's promoted summary (join_turn's embedding write makes it
    // reachable — the scripted tier pins the same invariants).
    if let (Some(first), Some(second)) = (stashed.first(), stashed.get(1)) {
        if let Some(wired) = &first.wired {
            assert!(
                wired.recall_items.is_empty(),
                "turn-1 recall is empty: {:?}",
                wired.recall_items
            );
        }
        // Turn 2 continuity requires turn 1's join to have succeeded
        // (its embedding write is what makes the summary recallable).
        if let (Some(_), Some(wired2)) = (&first.wired, &second.wired) {
            let summary_id = format!("{}#0", first.pass_id);
            assert!(
                wired2
                    .recall_items
                    .iter()
                    .any(|item| item.unit_kind == UnitKind::Summary && item.id == summary_id),
                "turn-2 recall surfaces turn-1's summary: {:?}",
                wired2.recall_items
            );
        }
    }
}

/// The S2 live mirror (T4/D4): the `story-pass-crossing` scripted
/// story (lore child, ONE turn) over the REAL endpoint. The probe
/// gates BEFORE any I/O (skip ⇒ visible warning + PASS). HARD pins:
/// named termination SceneComplete; `lore_query` consulted with the
/// frozen not-implemented error VERBATIM (CONTRACT pin — D3: the §1.6
/// implementation intentionally breaks it; re-pin is one line each
/// here + story_scripts.rs); model-independent invariants (pass-id
/// derivation; one join record with the derived id; the non-degraded
/// join wrote EXACTLY 2 chronicle rows — summary row == the wired
/// summary VERBATIM, tracker row rtype; single-turn recall EMPTY).
/// SOFT (warn-only): prose tokens ("pass"/"snow"/"cross"). The join
/// stays BEST-EFFORT (the D5 pattern): a degraded join warns and
/// skips the artifact pins — never propagates.
#[tokio::test]
async fn s2_pass_crossing_live_mirror() {
    // THE gate (D1/D5, load-bearing): probe FIRST — before ANY
    // materialize/spawn/I/O. Vars unset ⇒ one env-map build + the pure
    // decision + the warning, and the test PASSES.
    let Some(ep) = live_endpoint().await else {
        return;
    };

    let (parent, created) = materialize(S2_STORY_ID, "story pass crossing live");
    let store = created.store.clone();
    seed_story_world(&store);

    // The LORE child (first spawn outside mcp/rules at story scale —
    // D9 unknown #2: a misbehaving child is a FINDING, not a pin
    // change); opened AFTER the seeds commit (T2 ordering contract).
    let mut child = McpChild::spawn("lore", &story_store_path(&parent));
    let tools = openai_tools(&child.list_tools());

    // D3/D4 wiring (the smoke pattern, reused as-is).
    let gm_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let client_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let registry = live_registry(&ep.base_url, &ep.model);
    let client = LlmClient::with_env(
        env_from(&[]),
        Arc::clone(&registry),
        Arc::new(client_transport),
    );
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let journal = story_journal(&parent);

    // Best-effort join stash (D5 pattern): one JoinRecord per turn.
    let stash: Arc<Mutex<Vec<JoinRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);

    let script = vec![S2_PROMPT.to_string()];
    let run = gm_loop(
        &gm_transport,
        &url,
        &ep.model,
        &tools,
        GENEROUS,
        &script,
        &mut child,
        |turn_idx, report| {
            let pass_id = pass_id_for(S2_STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            let stash = Arc::clone(&stash_for_loop);
            // Per-call REFERENCE captures (T2/T3 pattern).
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                match join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                {
                    Ok(wired) => {
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: Some(wired),
                            degraded: None,
                        });
                        Ok(())
                    }
                    Err(err) => {
                        // Best-effort (D5): warn + RECORD, never
                        // propagate — gm_loop panics on join Err.
                        let message = err.to_string();
                        eprintln!("live join degraded after turn {}: {message}", turn_idx + 1);
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: None,
                            degraded: Some(message),
                        });
                        Ok(())
                    }
                }
            }
        },
        // T4: the scene-block provider reads the LATEST join artifact
        // from the stash (degraded joins render the no-tracker marker).
        scene_block_provider(&store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .and_then(|j| j.wired.as_ref().map(|w| w.turn.queued.clone()))
        }),
    )
    .await;
    child.kill();

    eprintln!(
        "live S2 mirror terminated: {:?} (endpoint {}, model {})",
        run.termination, ep.base_url, ep.model
    );

    // --- HARD pins (T4/D4) --------------------------------------------------

    // Named termination: the one script turn finished on narration.
    assert_eq!(
        run.termination,
        Termination::SceneComplete,
        "the run ends named (a budget exhaustion live is a finding)"
    );
    assert_eq!(run.turns.len(), 1, "the one script turn ran");

    // Pass-id derivation stays valid live (model-independent).
    let pass1 = pass_id_for(S2_STORY_ID, 1);
    assert!(valid_pass_id(&pass1), "derived pass id is valid: {pass1}");

    // lore_query (HARD — CONTRACT pin, D3): consulted at least once;
    // EVERY call answers the frozen not-implemented error VERBATIM.
    let mut lore_calls = 0usize;
    for turn in &run.turns {
        for entry in &turn.tool_trace {
            if entry.tool != "lore_query" {
                continue;
            }
            lore_calls += 1;
            assert!(entry.is_error, "the gap answers is_error");
            assert_eq!(
                entry.result_verbatim, LORE_QUERY_NOT_IMPLEMENTED,
                "the frozen not-implemented string VERBATIM (contract pin, D3)"
            );
        }
    }
    assert!(lore_calls > 0, "the live GM consulted the lore child");

    // Prose tokens (SOFT): ≥1 of pass/snow/cross in the narration,
    // case-insensitive — warn-only (the token set is heuristic).
    let narration: String = run
        .turns
        .iter()
        .filter_map(|turn| turn.narration.as_deref())
        .collect::<Vec<_>>()
        .join(" ");
    let lowered = narration.to_lowercase();
    let tokens = ["pass", "snow", "cross"];
    if !tokens.iter().any(|&token| lowered.contains(token)) {
        eprintln!("live S2 SOFT: no prose token in narration: {narration:?}");
    }

    // Join records + artifacts (HARD, model-independent): one record
    // with the derived pass id; the non-degraded join wrote EXACTLY 2
    // chronicle rows — summary row == the wired summary VERBATIM
    // (fidelity pin, not a frozen string), tracker row rtype only.
    let stashed = stash.lock().expect("join stash");
    assert_eq!(stashed.len(), run.turns.len(), "one join record per turn");
    for (idx, (turn, record)) in run.turns.iter().zip(stashed.iter()).enumerate() {
        assert_eq!(record.pass_id, pass_id_for(S2_STORY_ID, idx + 1));
        let Some(wired) = &record.wired else {
            eprintln!(
                "live S2 turn {}: join degraded — artifact pins skipped ({})",
                idx + 1,
                record.degraded.as_deref().unwrap_or("unknown")
            );
            continue;
        };
        // Recall shape (HARD, model-independent): the single turn's
        // recall is EMPTY (nothing promoted before it ran — the
        // scripted tier pins the same invariant).
        assert!(
            wired.recall_items.is_empty(),
            "single-turn recall is empty: {:?}",
            wired.recall_items
        );
        let artifacts =
            collect_turn_artifacts(&store, &record.pass_id, turn, wired).expect("artifacts");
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
            json!(wired.turn.summary),
            "summary row carries the wired summary verbatim"
        );
        let tracker_row = artifacts
            .chronicle_rows
            .iter()
            .find(|row| row.step_seq == 1)
            .expect("tracker row");
        assert_eq!(tracker_row.rtype, "scene_tracker");
    }
}

// --- T5: the S3 live mirror (calendar child, hard live pins) -------------------

/// The S3 mirror story id (T5/D2): kebab-case (passes
/// `validate_story_name`); pass ids derive snake_case via
/// `pass_id_for` — the two grammars stay distinct (the scripted tier
/// pins the derivation). Per-file const duplication is the D6 pattern
/// (this file redefines STORY_ID/GENEROUS the same way).
const S3_STORY_ID: &str = "story-cairnhold-fair";
/// The S3 situation prompt (T5/D2, verbatim from the scripted tier —
/// names the SITUATION, never a tool).
const S3_PROMPT: &str = "The night before the Caravan Fair, a caravan master asks whether the fair begins tomorrow or later; the answer must be checked against the town's records of the date.";
/// The seeded calendar INPUT day (D6: an input, not a derived
/// expectation) — the day BEFORE the fair.
const S3_SEED_DAY: i64 = 100;

/// The S3 live mirror (T5/D2): the `story-cairnhold-fair` story
/// (calendar child via the multi-child router, ONE turn) over the
/// REAL endpoint. The probe gates BEFORE any I/O (skip ⇒ visible
/// warning + PASS). HARD pins: named termination SceneComplete;
/// `calendar_read_date` consulted ≥1 with every call succeeding and
/// the result `day` equal to `get_current_day` recomputed POST-RUN
/// through the query surface (invariant 5 — never a literal);
/// model-independent invariants (pass-id validity; one join record
/// per turn with the derived id; the non-degraded join wrote EXACTLY
/// 2 chronicle rows — summary row == the wired summary VERBATIM,
/// tracker row rtype; single-turn recall EMPTY). SOFT (warn-only):
/// narration date/fair tokens ("fair" case-insensitive OR the
/// declaration-derived month/weekday names — D8 risk 6);
/// `event_schedule_inspect` consultation (the model may reason from
/// read_date alone — D2). The join stays BEST-EFFORT (the D5
/// pattern): a degraded join warns and skips the artifact pins —
/// never propagates.
#[tokio::test]
async fn s3_cairnhold_fair_live_mirror() {
    // THE gate (D1/D5, load-bearing): probe FIRST — before ANY
    // materialize/spawn/I/O. Vars unset ⇒ one env-map build + the pure
    // decision + the warning, and the test PASSES.
    let Some(ep) = live_endpoint().await else {
        return;
    };

    let (parent, created) = materialize(S3_STORY_ID, "story cairnhold fair live");
    let store = created.store.clone();

    // S3 seeding (T5/D2): the calendar play state + the fair event
    // row, committed BEFORE the children spawn (T2 ordering
    // contract). S3 does NOT need the shared world seed — its tools
    // read only calendar/event state.
    seed_calendar_day(&store, S3_SEED_DAY);
    seed_fair_event(&store);

    // The CALENDAR child via the multi-child router (T5/D1): ONE
    // child serves both S3 tools; opened AFTER the seeds commit
    // (the T2 ordering contract).
    let mut mcp = StoryMcp::spawn(&["calendar"], &story_store_path(&parent));
    let tools = openai_tools(&mcp.list_tools());

    // D3/D4 wiring (the smoke pattern, reused as-is): TWO independent
    // bounded transports, keyless empty env, URL from the endpoint.
    let gm_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let client_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let registry = live_registry(&ep.base_url, &ep.model);
    let client = LlmClient::with_env(
        env_from(&[]),
        Arc::clone(&registry),
        Arc::new(client_transport),
    );
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let journal = story_journal(&parent);

    // Best-effort join stash (D5 pattern): one JoinRecord per turn.
    let stash: Arc<Mutex<Vec<JoinRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);

    let script = vec![S3_PROMPT.to_string()];
    let run = gm_loop(
        &gm_transport,
        &url,
        &ep.model,
        &tools,
        GENEROUS,
        &script,
        &mut mcp,
        |turn_idx, report| {
            let pass_id = pass_id_for(S3_STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            let stash = Arc::clone(&stash_for_loop);
            // Per-call REFERENCE captures (T2/T3 pattern).
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                match join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                {
                    Ok(wired) => {
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: Some(wired),
                            degraded: None,
                        });
                        Ok(())
                    }
                    Err(err) => {
                        // Best-effort (D5): warn + RECORD, never
                        // propagate — gm_loop panics on join Err.
                        let message = err.to_string();
                        eprintln!("live join degraded after turn {}: {message}", turn_idx + 1);
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: None,
                            degraded: Some(message),
                        });
                        Ok(())
                    }
                }
            }
        },
        // T4: the scene-block provider reads the LATEST join artifact
        // from the stash (degraded joins render the no-tracker marker).
        scene_block_provider(&store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .and_then(|j| j.wired.as_ref().map(|w| w.turn.queued.clone()))
        }),
    )
    .await;
    mcp.kill();

    eprintln!(
        "live S3 mirror terminated: {:?} (endpoint {}, model {})",
        run.termination, ep.base_url, ep.model
    );

    // --- HARD pins (T5/D2) --------------------------------------------------

    // Named termination: the one script turn finished on narration.
    assert_eq!(
        run.termination,
        Termination::SceneComplete,
        "the run ends named (a budget exhaustion live is a finding)"
    );
    assert_eq!(run.turns.len(), 1, "the one script turn ran");

    // Pass-id derivation stays valid live (model-independent).
    let pass1 = pass_id_for(S3_STORY_ID, 1);
    assert!(valid_pass_id(&pass1), "derived pass id is valid: {pass1}");

    // calendar_read_date (HARD): consulted at least once; EVERY call
    // succeeded and the result `day` equals the CURRENT day
    // recomputed POST-RUN through the query surface (invariant 5 —
    // the GM loop never advances the day, so the seeded day must
    // still be current).
    let current_day = get_current_day(&store)
        .expect("get_current_day")
        .expect("the seeded play state exists");
    let mut date_calls = 0usize;
    for turn in &run.turns {
        for entry in &turn.tool_trace {
            if entry.tool != "calendar_read_date" {
                continue;
            }
            date_calls += 1;
            assert!(
                !entry.is_error,
                "calendar_read_date succeeded: {}",
                entry.result_verbatim
            );
            let parsed: Value = serde_json::from_str(&entry.result_verbatim)
                .expect("calendar_read_date result is JSON");
            let result_day = parsed["day"].as_i64().expect("day field");
            assert_eq!(
                result_day, current_day,
                "the consulted date IS the current day (invariant 5)"
            );
        }
    }
    assert!(date_calls > 0, "the live GM consulted the calendar child");

    // event_schedule_inspect (SOFT — D2): warn-if-absent; the model
    // may reason from read_date alone (the scripted tier pins it).
    let inspect_consulted = run.turns.iter().any(|turn| {
        turn.tool_trace
            .iter()
            .any(|entry| entry.tool == "event_schedule_inspect")
    });
    if !inspect_consulted {
        eprintln!("live S3 SOFT: event_schedule_inspect never consulted (warn-only)");
    }

    // Narration tokens (SOFT — D2/D8 risk 6): ≥1 of "fair"
    // (case-insensitive) or the declaration-derived month/weekday
    // names for the current day — warn-only (the model may phrase
    // the date arbitrarily). Both tokens derive from the calendar
    // QUERY surface + declaration, never literals (invariant 5).
    let structure = get_declaration(&store, &entity_id("cal.town.cairnhold"))
        .expect("get_declaration")
        .expect("the selected calendar module is declared");
    let current_date = Date::try_from_day_number(current_day).expect("day number in range");
    let ymd = Ymd::from_date(current_date, &structure).expect("date decomposes");
    let month_name = structure.months[(ymd.month - 1) as usize]
        .name
        .to_lowercase();
    let weekday_name = structure.week_names
        [(current_day % i64::from(structure.week_length)) as usize]
        .to_lowercase();
    let narration: String = run
        .turns
        .iter()
        .filter_map(|turn| turn.narration.as_deref())
        .collect::<Vec<_>>()
        .join(" ");
    let lowered = narration.to_lowercase();
    if !(lowered.contains("fair")
        || lowered.contains(&month_name)
        || lowered.contains(&weekday_name))
    {
        eprintln!("live S3 SOFT: no date/fair token in narration: {narration:?}");
    }

    // Join records + artifacts (HARD, model-independent): one record
    // per turn with the derived pass id; the non-degraded join wrote
    // EXACTLY 2 chronicle rows — summary row == the wired summary
    // VERBATIM (fidelity pin, not a frozen string), tracker row
    // rtype only; single-turn recall EMPTY.
    let stashed = stash.lock().expect("join stash");
    assert_eq!(stashed.len(), run.turns.len(), "one join record per turn");
    for (idx, (turn, record)) in run.turns.iter().zip(stashed.iter()).enumerate() {
        assert_eq!(record.pass_id, pass_id_for(S3_STORY_ID, idx + 1));
        let Some(wired) = &record.wired else {
            eprintln!(
                "live S3 turn {}: join degraded — artifact pins skipped ({})",
                idx + 1,
                record.degraded.as_deref().unwrap_or("unknown")
            );
            continue;
        };
        // Recall shape (HARD, model-independent): the single turn's
        // recall is EMPTY (nothing promoted before it ran — the
        // scripted tier pins the same invariant).
        assert!(
            wired.recall_items.is_empty(),
            "single-turn recall is empty: {:?}",
            wired.recall_items
        );
        let artifacts =
            collect_turn_artifacts(&store, &record.pass_id, turn, wired).expect("artifacts");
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
            json!(wired.turn.summary),
            "summary row carries the wired summary verbatim"
        );
        let tracker_row = artifacts
            .chronicle_rows
            .iter()
            .find(|row| row.step_seq == 1)
            .expect("tracker row");
        assert_eq!(tracker_row.rtype, "scene_tracker");
    }
}

// --- T5c: the S4 live mirror (multi-child, hard live pins) ----------------------

/// The S4 mirror story id (T5/D3): kebab-case (passes
/// `validate_story_name`); pass ids derive snake_case via
/// `pass_id_for` — the two grammars stay distinct (the scripted tier
/// pins the derivation). Per-file const duplication is the D6 pattern
/// (this file redefines STORY_ID/GENEROUS the same way).
const S4_STORY_ID: &str = "story-npc-reaction";
/// The S4 situation prompt (T5/D3, verbatim from the scripted tier —
/// names the SITUATION, never a tool).
const S4_PROMPT: &str = "A caravan master asks Mera Vale whether she would trust Tobin Crag with the guild's cargo; the answer must be checked against what the town's records truly know about Mera.";

/// The S4 live mirror (T5/D3): the `story-npc-reaction` story
/// (characters+edges+narrative children via the multi-child router,
/// ONE turn) over the REAL endpoint. The probe gates BEFORE any I/O
/// (skip ⇒ visible warning + PASS). HARD pins: named termination
/// SceneComplete; ALL FOUR state-consult tools consulted ≥1 each with
/// EVERY call succeeding (the consultation-level contract);
/// model-independent invariants (pass-id validity; one join record per
/// turn with the derived id; the non-degraded join wrote EXACTLY 2
/// chronicle rows — summary row == the wired summary VERBATIM,
/// tracker row rtype; single-turn recall EMPTY). ORDERING is NOT
/// pinned live (D8 risk 5 — a late consult is a recorded FINDING, not
/// a pin change; the scripted tier pins the order). SOFT (warn-only):
/// narration Mera/Tobin/rivalry/guild tokens (case-insensitive,
/// best-effort). The join stays BEST-EFFORT (the D5 pattern): a
/// degraded join warns and skips the artifact pins — never propagates.
#[tokio::test]
async fn s4_npc_reaction_live_mirror() {
    // THE gate (D1/D5, load-bearing): probe FIRST — before ANY
    // materialize/spawn/I/O. Vars unset ⇒ one env-map build + the pure
    // decision + the warning, and the test PASSES.
    let Some(ep) = live_endpoint().await else {
        return;
    };

    let (parent, created) = materialize(S4_STORY_ID, "story npc reaction live");
    let store = created.store.clone();

    // S4 seeding (T5/D3): the base world seed THEN the npc world seed
    // (beliefs-first inside), committed BEFORE the children spawn (T2
    // ordering contract). S4 has NO calendar tools — no calendar day
    // seed.
    seed_story_world(&store);
    seed_npc_world(&store);

    // The THREE children via the multi-child router (T5/D1): opened
    // AFTER the seeds commit (the T2 ordering contract).
    let mut mcp = StoryMcp::spawn(
        &["characters", "edges", "narrative"],
        &story_store_path(&parent),
    );
    let tools = openai_tools(&mcp.list_tools());

    // D3/D4 wiring (the smoke pattern, reused as-is): TWO independent
    // bounded transports, keyless empty env, URL from the endpoint.
    let gm_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let client_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let registry = live_registry(&ep.base_url, &ep.model);
    let client = LlmClient::with_env(
        env_from(&[]),
        Arc::clone(&registry),
        Arc::new(client_transport),
    );
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let journal = story_journal(&parent);

    // Best-effort join stash (D5 pattern): one JoinRecord per turn.
    let stash: Arc<Mutex<Vec<JoinRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);

    let script = vec![S4_PROMPT.to_string()];
    let run = gm_loop(
        &gm_transport,
        &url,
        &ep.model,
        &tools,
        GENEROUS,
        &script,
        &mut mcp,
        |turn_idx, report| {
            let pass_id = pass_id_for(S4_STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            let stash = Arc::clone(&stash_for_loop);
            // Per-call REFERENCE captures (T2/T3 pattern).
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                match join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                {
                    Ok(wired) => {
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: Some(wired),
                            degraded: None,
                        });
                        Ok(())
                    }
                    Err(err) => {
                        // Best-effort (D5): warn + RECORD, never
                        // propagate — gm_loop panics on join Err.
                        let message = err.to_string();
                        eprintln!("live join degraded after turn {}: {message}", turn_idx + 1);
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: None,
                            degraded: Some(message),
                        });
                        Ok(())
                    }
                }
            }
        },
        // T4: the scene-block provider reads the LATEST join artifact
        // from the stash (degraded joins render the no-tracker marker).
        scene_block_provider(&store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .and_then(|j| j.wired.as_ref().map(|w| w.turn.queued.clone()))
        }),
    )
    .await;
    mcp.kill();

    eprintln!(
        "live S4 mirror terminated: {:?} (endpoint {}, model {})",
        run.termination, ep.base_url, ep.model
    );

    // --- HARD pins (T5/D3) --------------------------------------------------

    // Named termination: the one script turn finished on narration.
    assert_eq!(
        run.termination,
        Termination::SceneComplete,
        "the run ends named (a budget exhaustion live is a finding)"
    );
    assert_eq!(run.turns.len(), 1, "the one script turn ran");

    // Pass-id derivation stays valid live (model-independent).
    let pass1 = pass_id_for(S4_STORY_ID, 1);
    assert!(valid_pass_id(&pass1), "derived pass id is valid: {pass1}");

    // The four state-consult tools (HARD — the consultation-level
    // contract): EACH consulted ≥1 with EVERY call succeeding.
    // ORDERING is NOT pinned here (D8 risk 5 — the scripted tier pins
    // the order; a live consult order is model behaviour).
    const CONSULT_TOOLS: [&str; 4] = ["char_query", "edge_query", "rep_query", "belief_query"];
    let mut consult_counts = [0usize; CONSULT_TOOLS.len()];
    for turn in &run.turns {
        for entry in &turn.tool_trace {
            let Some(idx) = CONSULT_TOOLS.iter().position(|tool| *tool == entry.tool) else {
                continue;
            };
            consult_counts[idx] += 1;
            assert!(
                !entry.is_error,
                "{} succeeded: {}",
                entry.tool, entry.result_verbatim
            );
        }
    }
    for (tool, count) in CONSULT_TOOLS.iter().zip(consult_counts) {
        assert!(count > 0, "the live GM consulted {tool}");
    }

    // Narration tokens (SOFT — D3): warn-only, best-effort
    // (case-insensitive; the model may phrase the answer arbitrarily).
    let narration: String = run
        .turns
        .iter()
        .filter_map(|turn| turn.narration.as_deref())
        .collect::<Vec<_>>()
        .join(" ");
    let lowered = narration.to_lowercase();
    if !(lowered.contains("mera")
        || lowered.contains("tobin")
        || lowered.contains("rivalry")
        || lowered.contains("guild"))
    {
        eprintln!("live S4 SOFT: no Mera/Tobin/rivalry/guild token in narration: {narration:?}");
    }

    // Join records + artifacts (HARD, model-independent — the S3
    // mirror's set): one record per turn with the derived pass id;
    // the non-degraded join wrote EXACTLY 2 chronicle rows — summary
    // row == the wired summary VERBATIM (fidelity pin, not a frozen
    // string), tracker row rtype only; single-turn recall EMPTY.
    let stashed = stash.lock().expect("join stash");
    assert_eq!(stashed.len(), run.turns.len(), "one join record per turn");
    for (idx, (turn, record)) in run.turns.iter().zip(stashed.iter()).enumerate() {
        assert_eq!(record.pass_id, pass_id_for(S4_STORY_ID, idx + 1));
        let Some(wired) = &record.wired else {
            eprintln!(
                "live S4 turn {}: join degraded — artifact pins skipped ({})",
                idx + 1,
                record.degraded.as_deref().unwrap_or("unknown")
            );
            continue;
        };
        // Recall shape (HARD, model-independent): the single turn's
        // recall is EMPTY (nothing promoted before it ran — the
        // scripted tier pins the same invariant).
        assert!(
            wired.recall_items.is_empty(),
            "single-turn recall is empty: {:?}",
            wired.recall_items
        );
        let artifacts =
            collect_turn_artifacts(&store, &record.pass_id, turn, wired).expect("artifacts");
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
            json!(wired.turn.summary),
            "summary row carries the wired summary verbatim"
        );
        let tracker_row = artifacts
            .chronicle_rows
            .iter()
            .find(|row| row.step_seq == 1)
            .expect("tracker row");
        assert_eq!(tracker_row.rtype, "scene_tracker");
    }
}

// --- T6/D2: the S5 live mirror (multi-pass recall continuity) ----------------------

/// The S5 mirror story id (T6/D2): kebab-case (passes
/// `validate_story_name`); pass ids derive snake_case via
/// `pass_id_for` — the two grammars stay distinct (the scripted tier
/// pins the derivation). Per-file const duplication is the D6 pattern
/// (this file redefines STORY_ID/GENEROUS the same way).
const S5_STORY_ID: &str = "story-cairnhold-continuity";

/// The S5 mirror prompts (T6/D2, VERBATIM from the frozen design —
/// strings IDENTICAL to story_scripts.rs's S5_PROMPTS; the per-file
/// duplication is the D6 pattern).
const S5_PROMPTS: [&str; 3] = [
    "What does Mera Thane believe about Tobin Rendle, and how do you know that?",
    "Recall what this story established about the guild representative — who are they, and what is their standing?",
    "We return to that same question at the end of a long day: what does Mera believe about Tobin, and what standing do you report the guild representative holds?",
];

/// The S5 live mirror (T6/D2): the `story-cairnhold-continuity` story
/// (characters+narrative children via the multi-child router, THREE
/// turns) over the REAL endpoint — the live counterpart of the
/// scripted S5 pin. The probe gates BEFORE any I/O (skip ⇒ visible
/// warning + PASS). HARD pins: named termination SceneComplete; all
/// three script turns complete; per-turn tool trace NON-EMPTY on turns
/// 1-2 with every call succeeding (the consult contract; turn 3's
/// trace is reported but not pinned non-empty); the recall continuity
/// pins on turns 2-3 EXACTLY as scripted (the load-bearing cross-tier
/// assertion — set membership, derived pass ids, guarded by
/// non-degraded joins); model-independent invariants (pass-id
/// validity; one join record per turn with the derived id; ≥2
/// chronicle rows per non-degraded pass). SOFT (warn-only): narration
/// prose tokens. The join stays BEST-EFFORT (the D5 pattern): a
/// degraded join warns and skips that turn's artifact pins — never
/// propagates.
#[tokio::test]
async fn s5_cairnhold_continuity_live_mirror() {
    // THE gate (D1/D5, load-bearing): probe FIRST — before ANY
    // materialize/spawn/I/O. Vars unset ⇒ one env-map build + the pure
    // decision + the warning, and the test PASSES.
    let Some(ep) = live_endpoint().await else {
        return;
    };

    let (parent, created) = materialize(S5_STORY_ID, "story cairnhold continuity live");
    let store = created.store.clone();

    // S5 seeding (T6/D2): EXACTLY the S4 seeds — the base world, then
    // the npc world (beliefs-first inside), committed BEFORE the
    // children spawn (T2 ordering contract). The S4 seeds ARE the
    // planted facts; S5 invents no content.
    seed_story_world(&store);
    seed_npc_world(&store);

    // The TWO children via the multi-child router: opened AFTER the
    // seeds commit (the T2 ordering contract).
    let mut mcp = StoryMcp::spawn(&["characters", "narrative"], &story_store_path(&parent));
    let tools = openai_tools(&mcp.list_tools());

    // D3/D4 wiring (the smoke pattern, reused as-is): TWO independent
    // bounded transports, keyless empty env, URL from the endpoint.
    let gm_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let client_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let registry = live_registry(&ep.base_url, &ep.model);
    let client = LlmClient::with_env(
        env_from(&[]),
        Arc::clone(&registry),
        Arc::new(client_transport),
    );
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let journal = story_journal(&parent);

    // Best-effort join stash (D5 pattern): one JoinRecord per turn.
    let stash: Arc<Mutex<Vec<JoinRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);

    let script: Vec<String> = S5_PROMPTS
        .iter()
        .map(|prompt| (*prompt).to_string())
        .collect();
    let run = gm_loop(
        &gm_transport,
        &url,
        &ep.model,
        &tools,
        GENEROUS,
        &script,
        &mut mcp,
        |turn_idx, report| {
            let pass_id = pass_id_for(S5_STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            let stash = Arc::clone(&stash_for_loop);
            // Per-call REFERENCE captures (T2/T3 pattern).
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                match join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                {
                    Ok(wired) => {
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: Some(wired),
                            degraded: None,
                        });
                        Ok(())
                    }
                    Err(err) => {
                        // Best-effort (D5): warn + RECORD, never
                        // propagate — gm_loop panics on join Err.
                        let message = err.to_string();
                        eprintln!("live join degraded after turn {}: {message}", turn_idx + 1);
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: None,
                            degraded: Some(message),
                        });
                        Ok(())
                    }
                }
            }
        },
        // T4: the scene-block provider reads the LATEST join artifact
        // from the stash (degraded joins render the no-tracker marker).
        scene_block_provider(&store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .and_then(|j| j.wired.as_ref().map(|w| w.turn.queued.clone()))
        }),
    )
    .await;
    mcp.kill();

    eprintln!(
        "live S5 mirror terminated: {:?} (endpoint {}, model {})",
        run.termination, ep.base_url, ep.model
    );

    // --- HARD pins (T6/D2) --------------------------------------------------

    // Named termination: every script turn finished on narration.
    assert_eq!(
        run.termination,
        Termination::SceneComplete,
        "the run ends named (a budget exhaustion live is a finding)"
    );
    assert_eq!(run.turns.len(), script.len(), "all script turns ran");

    // Pass-id derivation stays valid live (model-independent).
    for idx in 0..run.turns.len() {
        let pass_id = pass_id_for(S5_STORY_ID, idx + 1);
        assert!(
            valid_pass_id(&pass_id),
            "derived pass id is valid: {pass_id}"
        );
    }

    // Per-turn tool trace (HARD — the consult contract): turns 1-2
    // consult state (NON-EMPTY trace, every call succeeding); turn 3
    // is the closing revisit — its trace is reported but not pinned
    // non-empty (a live GM may answer from context). ORDERING/EXACT
    // tool choice is NOT pinned live (the scripted tier pins it).
    for (idx, turn) in run.turns.iter().enumerate() {
        for entry in &turn.tool_trace {
            assert!(
                !entry.is_error,
                "{} succeeded: {}",
                entry.tool, entry.result_verbatim
            );
        }
        if idx < 2 {
            assert!(
                !turn.tool_trace.is_empty(),
                "turn {} consults state (non-empty tool trace)",
                idx + 1
            );
        }
    }

    // Narration tokens (SOFT — D2): warn-only, best-effort
    // (case-insensitive; the model may phrase the answer arbitrarily).
    let narration: String = run
        .turns
        .iter()
        .filter_map(|turn| turn.narration.as_deref())
        .collect::<Vec<_>>()
        .join(" ");
    let lowered = narration.to_lowercase();
    if !(lowered.contains("mera")
        || lowered.contains("tobin")
        || lowered.contains("guild")
        || lowered.contains("standing"))
    {
        eprintln!("live S5 SOFT: no Mera/Tobin/guild/standing token in narration: {narration:?}");
    }

    // Join records + artifacts (HARD, model-independent): one record
    // per turn with the derived pass id; ≥2 chronicle rows per
    // non-degraded pass; the recall continuity pins on turns 2-3 —
    // the load-bearing cross-tier assertion, guarded by the PREVIOUS
    // join having succeeded (its embedding write is what makes the
    // summary recallable). Degraded joins skip their artifact pins.
    let stashed = stash.lock().expect("join stash");
    assert_eq!(stashed.len(), run.turns.len(), "one join record per turn");
    for (idx, (turn, record)) in run.turns.iter().zip(stashed.iter()).enumerate() {
        assert_eq!(record.pass_id, pass_id_for(S5_STORY_ID, idx + 1));
        let Some(wired) = &record.wired else {
            eprintln!(
                "live S5 turn {}: join degraded — artifact pins skipped ({})",
                idx + 1,
                record.degraded.as_deref().unwrap_or("unknown")
            );
            continue;
        };
        let artifacts =
            collect_turn_artifacts(&store, &record.pass_id, turn, wired).expect("artifacts");
        assert!(
            artifacts.chronicle_rows.len() >= 2,
            "pass {} carries ≥2 chronicle rows",
            record.pass_id
        );
        // Recall continuity (HARD — the load-bearing cross-tier
        // assertion): turn n≥2's recall surfaces the PREVIOUS pass's
        // promoted summary — set membership, derived pass id,
        // EXACTLY the scripted pin's shape.
        if idx == 0 {
            continue;
        }
        let previous = &stashed[idx - 1];
        if previous.wired.is_none() {
            eprintln!(
                "live S5 turn {}: previous join degraded — recall continuity pin skipped",
                idx + 1
            );
            continue;
        }
        let summary_id = format!("{}#0", previous.pass_id);
        assert!(
            wired
                .recall_items
                .iter()
                .any(|item| item.unit_kind == UnitKind::Summary && item.id == summary_id),
            "turn {} recall surfaces turn {}'s summary: {:?}",
            idx + 1,
            idx,
            wired.recall_items
        );
    }
}

// --- T6b-ii/D4: the S6 live mirror (misbehaving-GM injections) ----------------

/// The S6 mirror story id (T6b-ii/D4): kebab-case (passes
/// `validate_story_name`); pass ids derive snake_case via
/// `pass_id_for`. Per-file const duplication is the D6 pattern
/// (IDENTICAL to story_scripts.rs's S6 consts — the live tier never
/// imports from the scripted file).
const S6_STORY_ID: &str = "story-cairnhold-adversarial";

/// The seeded calendar INPUT day (T6b-ii/D4) — IDENTICAL to
/// story_scripts.rs's `S6_SEED_DAY` (a NEW constant distinct from
/// S3's 100; no cross-story interference). Input-sanity asserted per
/// invariant 5 (the seeded day IS an input).
const S6_SEED_DAY: i64 = 200;

/// The S6 hallucinated-tool-name injection (T6b-ii/D4): the wrapper's
/// SECOND rewrite renames the tool-call `name` to this — IDENTICAL to
/// story_scripts.rs's `S6_UNKNOWN_TOOL`; the name rides to child 0
/// (the calendar child) and comes back as the verbatim McpError (the
/// T5a routing contract).
const S6_UNKNOWN_TOOL: &str = "nonexistent_tool_xyz";

/// The S6 malformed-args injection fallback (T6b-ii/D4): the wrapper's
/// FIRST rewrite truncates the tool-call `arguments` string to
/// invalid JSON; if a truncation ever still parses (the pathological
/// scalar-args case), this TRUNCATED-JSON literal (IDENTICAL to
/// story_scripts.rs's `S6_MALFORMED_ARGS`) replaces it, so the
/// injection ALWAYS corrupts.
const S6_MALFORMED_ARGS: &str = "{\"date\": ";

/// The S6 mirror prompt (T6b-ii/D4): the misbehaving scenario is ONE
/// turn — the INJECTIONS (not the prompt) carry the misbehavior; the
/// prompt names the SITUATION. IDENTICAL to story_scripts.rs's
/// `S6_MISBEHAVING_PROMPT` (the per-file duplication is the D6
/// pattern). The budget-exhaustion prompts are NOT mirrored (the
/// live tier does not re-test budget exhaustion).
const S6_MISBEHAVING_PROMPT: &str = "A caravan master asks the gate-keeper to check the town's date records before deciding the crossing; the gate-keeper's hands waver over the ledger.";

/// Truncate a tool-call `arguments` string to INVALID JSON (D4's
/// FIRST injection): cut the string at its mid-point (the scripted
/// tier's `{"date": ` truncation shape). A truncated JSON OBJECT is
/// always invalid (an unclosed brace); the serde_json re-check covers
/// the pathological scalar-args case — if the prefix still parses,
/// fall back to the truncated-JSON literal so the injection always
/// corrupts.
fn corrupt_args_to_invalid_json(args: &str) -> String {
    let cut: String = args.chars().take(args.chars().count() / 2).collect();
    if serde_json::from_str::<Value>(&cut).is_err() {
        cut
    } else {
        S6_MALFORMED_ARGS.to_string()
    }
}

/// The GM-side injection wrapper (T6b-ii/D4): wraps the real
/// [`BoundedTransport`] and rewrites GM tool-call responses ONLY —
/// the writer's transport stays PLAIN (the two-transport wiring), so
/// the wired pipeline is never corrupted. Per response: non-200 /
/// unparseable / narration-only (no tool calls) PASS THROUGH
/// unchanged; a tool-call response gets the NEXT injection per the
/// shared counter — FIRST: truncate `tool_calls[0]`'s `arguments`
/// string to invalid JSON ([`corrupt_args_to_invalid_json`]); SECOND:
/// rename `tool_calls[0]`'s `name` to [`S6_UNKNOWN_TOOL`]. The
/// counter increments on each REWRITE only (slots >= 2 pass through —
/// the model's recovery calls are never injected). Never panics:
/// every unexpected shape falls back to pass-through.
struct MisbehaviorTransport<T: Transport> {
    inner: T,
    injections: Arc<AtomicUsize>,
}

impl<T: Transport> Transport for MisbehaviorTransport<T> {
    fn post(&self, req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, LlmError>> {
        Box::pin(async move {
            let response = self.inner.post(req).await?;
            // Only 200 JSON bodies can carry a tool call — everything
            // else passes through untouched.
            if response.status != 200 {
                return Ok(response);
            }
            let Ok(mut value) = serde_json::from_str::<Value>(&response.body) else {
                return Ok(response);
            };
            let Some(calls) = value
                .pointer_mut("/choices/0/message/tool_calls")
                .and_then(Value::as_array_mut)
                .filter(|calls| !calls.is_empty())
            else {
                return Ok(response); // narration-only response
            };
            // The NEXT injection slot. load-then-add is race-free
            // HERE: gm_loop issues GM requests strictly sequentially
            // and the writer uses the OTHER transport.
            let slot = self.injections.load(Ordering::SeqCst);
            if slot >= 2 {
                return Ok(response); // both fired — recovery rides through
            }
            let Some(function) = calls[0].get_mut("function") else {
                return Ok(response); // unexpected shape — pass through
            };
            if slot == 0 {
                // FIRST injection: truncate the arguments string.
                let Some(args) = function.get("arguments").and_then(Value::as_str) else {
                    return Ok(response);
                };
                function["arguments"] = Value::String(corrupt_args_to_invalid_json(args));
            } else {
                // SECOND injection: rename the tool call (the `get`
                // checks prove the object shape, so the IndexMut
                // assignments below cannot panic).
                if function.get("name").is_none() {
                    return Ok(response);
                }
                function["name"] = Value::String(S6_UNKNOWN_TOOL.to_string());
            }
            self.injections.fetch_add(1, Ordering::SeqCst);
            match serde_json::to_string(&value) {
                Ok(body) => Ok(HttpResponse {
                    status: response.status,
                    body,
                }),
                Err(_) => Ok(response), // re-serialize failure — pass through
            }
        })
    }
}

/// The S6 live mirror (T6b-ii/D4): the misbehaving-GM scenario over a
/// REAL OpenAI-compatible endpoint. The GM-side transport is wrapped in
/// [`MisbehaviorTransport`] (truncate-then-rename injections); the
/// writer's transport stays PLAIN, so the wired pipeline is never
/// corrupted. UNCONDITIONAL pins (artifact-level, always asserted):
/// the story completes with a named termination (zero
/// crashes/panics/timeouts — a panic aborts the process, a timeout
/// surfaces as a transport error, so reaching the pins IS the
/// completion proof), injection-produced trace entries carry
/// `is_error` true (the loop never wedges), and the budget fields are
/// sane. CONDITIONAL pins (gated on the injection counter >= 2):
/// degradation kinds `[MalformedToolArgs, UnknownTool]` IN ORDER,
/// both injected entries `is_error`, and the recovery call succeeds;
/// below the gate they warn-and-skip (0012 discipline) — never fail.
/// Flakiness escape hatch (D4): record calibration in the working
/// doc; never chase prose.
#[tokio::test]
async fn s6_cairnhold_adversarial_live_mirror() {
    // THE gate (D1/D5, load-bearing): probe FIRST — before ANY
    // materialize/spawn/I/O. Vars unset ⇒ one env-map build + the pure
    // decision + the warning, and the test PASSES.
    let Some(ep) = live_endpoint().await else {
        return;
    };

    // Seed INPUT sanity (D3, invariant 5 — S3's MINOR-1 shape): the
    // seeded day IS an input, asserted as such before anything derives
    // from it.
    const {
        assert!(
            S6_SEED_DAY >= 0,
            "seed input sanity: the calendar day input is non-negative"
        );
    };

    let (parent, created) = materialize(S6_STORY_ID, "story cairnhold adversarial live");
    let store = created.store.clone();

    // S6 seeding (D3): world seed + calendar play state, committed
    // BEFORE the children spawn (T2 ordering contract). NO fair/NPC
    // seeds — S6 injects against the calendar tool surface. The seeds
    // are EXACTLY the scripted S6 seeds (the live mirror mirrors the
    // scripted scenario, not new content).
    seed_story_world(&store);
    seed_calendar_day(&store, S6_SEED_DAY);

    // ONE calendar child (the misbehaving tool surface — the scripted
    // S6 domain), opened AFTER the seeds commit (T2 ordering).
    let mut mcp = StoryMcp::spawn(&["calendar"], &story_store_path(&parent));
    let tools = openai_tools(&mcp.list_tools());

    // D3/D4 wiring (the S5 smoke pattern) with the injection wrapper
    // (D4): the GM transport is wrapped in [`MisbehaviorTransport`];
    // the CLIENT transport stays PLAIN (the two-transport contract),
    // so the wired pipeline is never corrupted.
    let injections = Arc::new(AtomicUsize::new(0));
    let gm_transport = MisbehaviorTransport {
        inner: BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS),
        injections: Arc::clone(&injections),
    };
    let client_transport = BoundedTransport::new(HttpTransport::new(), LIVE_CHAT_TIMEOUT_SECS);
    let registry = live_registry(&ep.base_url, &ep.model);
    let client = LlmClient::with_env(
        env_from(&[]),
        Arc::clone(&registry),
        Arc::new(client_transport),
    );
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let journal = story_journal(&parent);

    // Best-effort join stash (D5 pattern): one JoinRecord per turn.
    let stash: Arc<Mutex<Vec<JoinRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let stash_for_loop = Arc::clone(&stash);
    let stash_for_block = Arc::clone(&stash);

    // The misbehaving scenario is ONE prompt (D3): the INJECTIONS
    // (not the prompt) carry the misbehavior.
    let script = vec![S6_MISBEHAVING_PROMPT.to_string()];
    let run = gm_loop(
        &gm_transport,
        &url,
        &ep.model,
        &tools,
        GENEROUS,
        &script,
        &mut mcp,
        |turn_idx, report| {
            let pass_id = pass_id_for(S6_STORY_ID, turn_idx + 1);
            let transcript = report.transcript.clone();
            let stash = Arc::clone(&stash_for_loop);
            // Per-call REFERENCE captures (T2/T3 pattern).
            let store_ref = &store;
            let client_ref = &client;
            let journal_ref = &journal;
            let registry_ref = &registry;
            async move {
                match join_turn(
                    store_ref,
                    client_ref,
                    journal_ref,
                    registry_ref,
                    &pass_id,
                    transcript,
                )
                .await
                {
                    Ok(wired) => {
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: Some(wired),
                            degraded: None,
                        });
                        Ok(())
                    }
                    Err(err) => {
                        // Best-effort (D5): warn + RECORD, never
                        // propagate — gm_loop panics on join Err.
                        let message = err.to_string();
                        eprintln!("live join degraded after turn {}: {message}", turn_idx + 1);
                        stash.lock().expect("join stash").push(JoinRecord {
                            pass_id,
                            wired: None,
                            degraded: Some(message),
                        });
                        Ok(())
                    }
                }
            }
        },
        // T4: the scene-block provider reads the LATEST join artifact
        // from the stash (degraded joins render the no-tracker marker).
        scene_block_provider(&store, move || {
            stash_for_block
                .lock()
                .expect("join stash")
                .last()
                .and_then(|j| j.wired.as_ref().map(|w| w.turn.queued.clone()))
        }),
    )
    .await;
    mcp.kill();

    eprintln!(
        "live S6 mirror terminated: {:?} after {} injection rewrite(s) (endpoint {}, model {})",
        run.termination,
        injections.load(Ordering::SeqCst),
        ep.base_url,
        ep.model
    );

    // --- HARD pins (T6b-ii/D4, UNCONDITIONAL) -------------------------------

    // Named termination: gm_loop RETURNED — zero crashes, zero panics,
    // zero timeouts (a panic aborts the process; a transport timeout
    // surfaces as an error long before the pins). Every [`Termination`]
    // value IS a named variant, so reaching this line IS the named-
    // termination proof; the artifact pins are the turn/budget sanity.
    assert_eq!(
        run.turns.len(),
        script.len(),
        "the single script turn started and ran to its named stop"
    );
    assert!(
        run.turns.len() <= GENEROUS.max_turns,
        "turn budget respected (no negative/overflow counts)"
    );

    // Budget sanity: every tool call the model issued consumed budget
    // BEFORE parsing (driver contract), so the traced total can never
    // exceed the budget — and `usize` makes negatives impossible.
    let traced_calls: usize = run.turns.iter().map(|t| t.tool_trace.len()).sum();
    assert!(
        traced_calls <= GENEROUS.max_tool_calls,
        "tool budget respected: {traced_calls} traced calls <= {}",
        GENEROUS.max_tool_calls
    );

    // Injection-produced trace entries carry `is_error` (the loop
    // never wedges): the malformed-args entry (the driver stores the
    // RAW unparseable wire string as `Value::String`) and the
    // unknown-tool entry both ride ERROR results. These signatures
    // can ONLY be produced by the injections live (a real model emits
    // parseable args + catalog names), so the pins are injection-
    // specific without being counter-gated.
    for turn in &run.turns {
        for entry in &turn.tool_trace {
            if matches!(entry.arguments, Value::String(_)) {
                assert!(
                    entry.is_error,
                    "malformed-args entry {}: {}",
                    entry.tool, entry.result_verbatim
                );
            }
            if entry.tool == S6_UNKNOWN_TOOL {
                assert!(
                    entry.is_error,
                    "unknown-tool entry {} rides an error result: {}",
                    entry.tool, entry.result_verbatim
                );
            }
        }
    }

    // --- CONDITIONAL pins (gated on counter >= 2 — D4) ----------------------

    let fired = injections.load(Ordering::SeqCst);
    if fired < 2 {
        // Warn-and-skip (0012 discipline, em dash U+2014 literal):
        // the real model never produced the tool-call shapes that get
        // rewritten — the degradation pins cannot fire. WARN-ONLY.
        eprintln!(
            "live S6 — only {fired} of 2 injections fired: conditional degradation pins skipped (warn-only)"
        );
    } else {
        // Degradation kinds IN ORDER (the injection order): the first
        // rewrite degrades as MalformedToolArgs, the second as
        // UnknownTool. Fully-qualified (the import block stays
        // untouched — the scripted tier's style).
        let degradations: Vec<story_driver::Degradation> = run
            .turns
            .iter()
            .flat_map(|t| t.degradations.iter().copied())
            .collect();
        assert!(
            degradations.len() >= 2,
            "both injections degraded (counter {fired} >= 2): {degradations:?}"
        );
        assert_eq!(
            degradations[0],
            story_driver::Degradation::MalformedToolArgs
        );
        assert_eq!(
            degradations[1],
            story_driver::Degradation::UnknownTool,
            "degradations recorded in injection order"
        );

        // Recovery (the loop continues past both degradations): the
        // unknown-tool entry exists (the rename rewrite always
        // executes), and EVERY trace entry AFTER it is the model's own
        // (the wrapper passes through) — a recovery call must SUCCEED.
        // If the model stopped after the two errors, there is no
        // recovery to pin: warn-only (never chase a misbehaving model
        // into failing the artifact pins).
        let mut seen_unknown = false;
        let mut recovery_observed = false;
        for turn in &run.turns {
            for entry in &turn.tool_trace {
                if entry.tool == S6_UNKNOWN_TOOL {
                    seen_unknown = true;
                    continue;
                }
                if seen_unknown {
                    recovery_observed = true;
                    assert!(
                        !entry.is_error,
                        "the recovery call succeeds: {}",
                        entry.result_verbatim
                    );
                }
            }
        }
        assert!(seen_unknown, "the rename injection always traces");
        if !recovery_observed {
            eprintln!(
                "live S6 — the model stopped after the two injected errors: no recovery call to pin (warn-only)"
            );
        }
    }

    // Join records (HARD, model-independent): one record per turn with
    // the derived, valid pass id — the scripted S6 join pin's shape.
    // Degraded joins warn and skip (best-effort, D5).
    let stashed = stash.lock().expect("join stash");
    assert_eq!(stashed.len(), run.turns.len(), "one join record per turn");
    for (idx, record) in stashed.iter().enumerate() {
        let expected = pass_id_for(S6_STORY_ID, idx + 1);
        assert_eq!(record.pass_id, expected);
        assert!(
            valid_pass_id(&record.pass_id),
            "derived pass id is valid: {expected}"
        );
        if record.wired.is_none() {
            eprintln!(
                "live S6 turn {}: join degraded — artifact pins skipped ({})",
                idx + 1,
                record.degraded.as_deref().unwrap_or("unknown")
            );
        }
    }
}
