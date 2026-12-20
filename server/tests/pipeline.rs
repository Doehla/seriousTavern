//! 0009-T4 integration suite: the §6.1 per-turn pipeline end-to-end —
//! exactly-one-call-per-stage, chronicle records with the D6 visibility
//! split, named validation failures (D4), the journal replay seam (D5/D7,
//! zero extra transport calls on Reinject), bounded retry (A4), the
//! pass-id grammar guard (D7), and the schema-const golden diff (AC3).
//! Fully deterministic: FakeTransport only, fixed journal clocks, no
//! wall clock, no network.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::chronicle::{self, RecordFilter, Visibility};
use serious_tavern::flow::{FlowError, Journal, JournalError, JournalRecord};
use serious_tavern::llm::{
    ChatMsg, EnvFn, FakeTransport, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::pipeline::{
    CallSpec, PipelineError, QueuedTracker, SCENE_TRACKER_SCHEMA, SceneTracker, TurnContext,
    run_turn_pipeline, summary, tracker, valid_pass_id,
};
use serious_tavern::store::Store;
use serious_tavern::store::executor::DoltStoreExecutor;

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
            "st-pipe-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        let _ = fs::remove_file(&path);
        Self { path }
    }

    fn create(&self) -> Store {
        Store::create(&self.path).expect("Store::create")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Test-scoped temp journal root (same pattern as the flow suite):
/// unique per test, removed on drop.
struct TempRoot {
    dir: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "st-pipe-journal-{}-{}-{}",
            std::process::id(),
            label,
            n
        ));
        let _ = fs::remove_dir_all(&dir); // stale from a failed run
        fs::create_dir_all(&dir).expect("create temp journal dir");
        Self { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn env_from(vars: &[(&'static str, &'static str)]) -> EnvFn {
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    Arc::new(move |name: &str| {
        vars.iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .ok_or(std::env::VarError::NotPresent)
    })
}

/// One profile "p" wired to BOTH pipeline roles (summary + tracker);
/// FakeTransport ignores the URL, so the endpoint is a placeholder.
fn registry() -> Arc<Registry> {
    let mut config = LlmConfig::default();
    config.profiles.insert(
        "p".to_string(),
        Profile {
            base_url: "http://x/v1".to_string(),
            model: "m".to_string(),
            format: WireFormat::Chat,
            api_key_env: Some("TEST_KEY".to_string()),
            source: None,
            fallback: vec![],
            params: None,
        },
    );
    config.roles.insert(Role::Summarization, "p".to_string());
    config.roles.insert(Role::SceneTracker, "p".to_string());
    Arc::new(Registry::new(config).expect("registry"))
}

fn client(transport: Arc<FakeTransport>) -> LlmClient {
    LlmClient::with_env(env_from(&[("TEST_KEY", "secret")]), registry(), transport)
}

fn summary_text() -> &'static str {
    "A hooded stranger enters the tavern."
}

/// A schema-conforming tracker model output (as a JSON string).
fn tracker_value() -> Value {
    json!({
        "time": "dusk",
        "location": "tavern",
        "weather": "rain",
        "topics": {
            "primaryTopic": "the map",
            "emotionalTone": "wary",
            "interactionTheme": "negotiation"
        },
        "characters": [
            {
                "name": "stranger",
                "outfit": "grey cloak",
                "postureAndInteraction": "keeps distance"
            }
        ]
    })
}

/// Canned chat shape: summary first (step_seq 0), tracker second (1).
fn responses() -> Vec<Value> {
    vec![
        json!({ "choices": [{ "message": { "content": summary_text() } }] }),
        json!({
            "choices": [{ "message": { "content": tracker_value().to_string() } }]
        }),
    ]
}

fn ctx(pass_id: &str, day: i64) -> TurnContext {
    let spec = || CallSpec {
        profile_id: "p".to_string(),
        model: "m".to_string(),
    };
    TurnContext::new(
        pass_id,
        day,
        vec![ChatMsg::user("hello"), ChatMsg::assistant("hi")],
        spec(),
        spec(),
    )
}

/// The expected journal sidecar path for a pass.
fn sidecar(root: &Path, pass_id: &str) -> PathBuf {
    root.join(format!("{pass_id}.jsonl"))
}

#[tokio::test]
async fn one_pass_makes_exactly_one_call_per_stage() {
    let tmp = TempStore::new("e2e");
    let store = tmp.create();
    let jroot = TempRoot::new("e2e");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    let transport = Arc::new(FakeTransport::new(responses()));
    let client = client(transport.clone());
    let mut executor = DoltStoreExecutor::new(&store);

    let result = run_turn_pipeline(ctx("pass_a", 3), &client, &journal, &mut executor)
        .await
        .expect("pipeline succeeds");

    // Exactly one model call per stage, in fixed order (summary 0, tracker 1).
    let reqs = transport.requests();
    assert_eq!(reqs.len(), 2, "one call per stage");

    assert_eq!(result.summary, summary_text());
    assert_eq!(result.tracker.location, "tavern");
    assert_eq!(result.tracker.topics.primary_topic, "the map");
    // Next-turn handoff (A2/D3): the queued tracker is this turn's.
    assert_eq!(result.queued.pass_id, "pass_a");
    assert_eq!(result.queued.day, 3);
    assert_eq!(result.queued.tracker, result.tracker);

    // The caller drives the barrier: staged chronicle writes land here.
    store.checkpoint("pass_a", "barrier").expect("checkpoint");
    let rows = chronicle::query(
        &store,
        &RecordFilter {
            day: None,
            day_range: None,
            scope: None,
            rtype: None,
            visibility: None,
        },
        None,
    )
    .expect("query");
    assert_eq!(rows.len(), 2, "summary + tracker records");
    // Ordered by (day, pass_id, step_seq): summary first, tracker second.
    assert_eq!(rows[0].step_seq, 0);
    assert_eq!(rows[0].rtype, "summary");
    assert_eq!(rows[0].visibility, Visibility::Player, "D6 split");
    assert_eq!(rows[1].step_seq, 1);
    assert_eq!(rows[1].rtype, "scene_tracker");
    assert_eq!(rows[1].visibility, Visibility::Gm, "D6 split");
    for row in &rows {
        assert_eq!(row.pass_id, "pass_a");
        assert_eq!(row.day, 3);
        assert_eq!(row.scope, "turn");
    }
}

#[tokio::test]
async fn journal_records_capture_call_identity() {
    let tmp = TempStore::new("jshape");
    let store = tmp.create();
    let jroot = TempRoot::new("jshape");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    let transport = Arc::new(FakeTransport::new(responses()));
    let client = client(transport.clone());
    let mut executor = DoltStoreExecutor::new(&store);

    run_turn_pipeline(ctx("pass_a", 1), &client, &journal, &mut executor)
        .await
        .expect("pipeline succeeds");

    // One NDJSON record per live call, journaled verbatim (D5).
    let text = fs::read_to_string(sidecar(jroot.path(), "pass_a")).expect("sidecar");
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("ndjson"))
        .collect();
    assert_eq!(lines.len(), 2);
    for (i, line) in lines.iter().enumerate() {
        assert_eq!(line["pass_id"], json!("pass_a"));
        assert_eq!(line["step_seq"], json!(i));
        assert_eq!(line["profile_id"], json!("p"));
        assert_eq!(line["model"], json!("m"));
        assert_eq!(line["timestamp"], json!("t0"), "fixed clock (D5)");
        let hash = line["input_hash"].as_str().expect("hash");
        assert_eq!(hash.len(), 64, "sha256 hex");
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }
    assert_eq!(lines[0]["output"], json!(summary_text()));
    assert_eq!(
        lines[1]["output"],
        json!(tracker_value().to_string()),
        "tracker output journaled as the raw model string"
    );
    assert_ne!(
        lines[0]["input_hash"], lines[1]["input_hash"],
        "distinct prompts hash distinctly"
    );
}

#[tokio::test]
async fn replay_reinjects_without_extra_transport_calls() {
    let tmp = TempStore::new("replay");
    let store = tmp.create();
    let jroot = TempRoot::new("replay");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    let transport = Arc::new(FakeTransport::new(responses()));
    let client = client(transport.clone());
    let mut executor = DoltStoreExecutor::new(&store);

    let first = run_turn_pipeline(ctx("pass_a", 3), &client, &journal, &mut executor)
        .await
        .expect("first run");
    let calls_after_first = transport.requests().len();
    assert_eq!(calls_after_first, 2);

    // Second run: SAME pass id + transcript ⇒ identical input hashes ⇒ the
    // journal says Reinject for both calls (D5/D7): zero extra transport
    // calls, identical outputs. Fresh store so the chronicle PK
    // (`pass_id#step_seq`, OQ-1) does not collide with the first run's.
    let tmp2 = TempStore::new("replay2");
    let store2 = tmp2.create();
    let mut executor2 = DoltStoreExecutor::new(&store2);
    let journal2 = Journal::with_clock(jroot.path(), || "t1".to_string());
    let second = run_turn_pipeline(ctx("pass_a", 3), &client, &journal2, &mut executor2)
        .await
        .expect("replay run");

    assert_eq!(
        transport.requests().len(),
        calls_after_first,
        "Reinject must not touch the transport"
    );
    assert_eq!(second.summary, first.summary);
    assert_eq!(second.tracker, first.tracker);
    // No new journal lines were appended on the replay (idempotent).
    let text = fs::read_to_string(sidecar(jroot.path(), "pass_a")).expect("sidecar");
    assert_eq!(text.lines().count(), 2);
}

/// Unwrap the named `scene_tracker` stage failure and return its message
/// (D4: every deviation is a NAMED failure, never silent).
fn tracker_stage_message(err: PipelineError) -> String {
    match err {
        PipelineError::StageFailed(FlowError::StageFailed { step, message }) => {
            assert_eq!(step, "scene_tracker");
            message
        }
        other => panic!("expected scene_tracker stage failure, got {other:?}"),
    }
}

/// Run one pass whose tracker output is `tracker` (the summary stays
/// valid); returns the pipeline error for assertions.
async fn run_with_tracker(tracker: Value) -> PipelineError {
    let tmp = TempStore::new("bad-tracker");
    let store = tmp.create();
    let jroot = TempRoot::new("bad-tracker");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    let transport = Arc::new(FakeTransport::new(vec![
        json!({ "choices": [{ "message": { "content": summary_text() } }] }),
        json!({ "choices": [{ "message": { "content": tracker.to_string() } }] }),
    ]));
    let client = client(transport);
    let mut executor = DoltStoreExecutor::new(&store);
    run_turn_pipeline(ctx("pass_a", 1), &client, &journal, &mut executor)
        .await
        .expect_err("invalid tracker must fail the pass")
}

#[tokio::test]
async fn tracker_missing_key_is_a_named_field_failure() {
    let mut bad = tracker_value();
    bad.as_object_mut().expect("object").remove("weather");
    let msg = tracker_stage_message(run_with_tracker(bad).await);
    assert_eq!(msg, "invalid tracker field: weather");
}

#[tokio::test]
async fn tracker_wrong_type_is_a_named_field_failure() {
    let mut bad = tracker_value();
    bad["characters"][0]
        .as_object_mut()
        .expect("object")
        .insert("outfit".to_string(), json!(42));
    let msg = tracker_stage_message(run_with_tracker(bad).await);
    assert_eq!(msg, "invalid tracker field: characters[0].outfit");
}

#[tokio::test]
async fn tracker_unknown_key_is_refused_like_a_missing_one() {
    let mut bad = tracker_value();
    bad.as_object_mut()
        .expect("object")
        .insert("mood".to_string(), json!("calm"));
    let msg = tracker_stage_message(run_with_tracker(bad).await);
    assert_eq!(msg, "invalid tracker field: mood");
}

#[tokio::test]
async fn tracker_not_an_object_is_a_schema_mismatch() {
    let msg = tracker_stage_message(run_with_tracker(json!([1, 2])).await);
    assert_eq!(msg, "tracker output is not a JSON object (schema mismatch)");
}

#[tokio::test]
async fn empty_summary_is_a_named_failure() {
    let tmp = TempStore::new("empty-summary");
    let store = tmp.create();
    let jroot = TempRoot::new("empty-summary");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    let transport = Arc::new(FakeTransport::new(vec![
        // Blank user-facing output: never a silent blank write (D4).
        json!({ "choices": [{ "message": { "content": "   " } }] }),
        json!({
            "choices": [{ "message": { "content": tracker_value().to_string() } }]
        }),
    ]));
    let client = client(transport);
    let mut executor = DoltStoreExecutor::new(&store);
    let err = run_turn_pipeline(ctx("pass_a", 1), &client, &journal, &mut executor)
        .await
        .expect_err("empty summary must fail the pass");
    match err {
        PipelineError::StageFailed(FlowError::StageFailed { step, message }) => {
            assert_eq!(step, "summary");
            assert_eq!(message, "summary output is empty");
        }
        other => panic!("expected summary stage failure, got {other:?}"),
    }
}

async fn run_with_pass_id(pass_id: &str) -> PipelineError {
    let tmp = TempStore::new("pass-id");
    let store = tmp.create();
    let jroot = TempRoot::new("pass-id");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    let transport = Arc::new(FakeTransport::new(responses()));
    let client = client(transport.clone());
    let mut executor = DoltStoreExecutor::new(&store);
    let err = run_turn_pipeline(ctx(pass_id, 1), &client, &journal, &mut executor)
        .await
        .expect_err("invalid pass id must fail before any model call");
    assert_eq!(transport.requests().len(), 0, "guard runs before run 1");
    err
}

#[tokio::test]
async fn pass_id_grammar_is_enforced() {
    for bad in ["Pass A", "9abc", "ok!", "", "pass-a"] {
        let err = run_with_pass_id(bad).await;
        match err {
            PipelineError::PassIdInvalid(id) => assert_eq!(id, bad),
            other => panic!("expected PassIdInvalid({bad:?}), got {other:?}"),
        }
    }
}

#[tokio::test]
async fn bounded_retry_recovers_from_one_transient_failure() {
    let tmp = TempStore::new("retry-ok");
    let store = tmp.create();
    let jroot = TempRoot::new("retry-ok");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    // Summary call: 500, then succeeds on the single bounded retry (A4);
    // tracker call: succeeds first try.
    let transport = Arc::new(FakeTransport::with_statuses(vec![
        (500, json!({})),
        (
            200,
            json!({ "choices": [{ "message": { "content": summary_text() } }] }),
        ),
        (
            200,
            json!({ "choices": [{ "message": { "content": tracker_value().to_string() } }] }),
        ),
    ]));
    let client = client(transport.clone());
    let mut executor = DoltStoreExecutor::new(&store);

    let result = run_turn_pipeline(ctx("pass_a", 1), &client, &journal, &mut executor)
        .await
        .expect("retry recovers");
    assert_eq!(result.summary, summary_text());
    assert_eq!(
        transport.requests().len(),
        3,
        "one retry, then on with the pass"
    );
}

#[tokio::test]
async fn bounded_retry_second_failure_is_named() {
    let tmp = TempStore::new("retry-bad");
    let store = tmp.create();
    let jroot = TempRoot::new("retry-bad");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    // Both the call and its single retry fail: the LlmError is mapped,
    // never swallowed or looped (D4/A4).
    let transport = Arc::new(FakeTransport::with_statuses(vec![(500, json!({})); 2]));
    let client = client(transport.clone());
    let mut executor = DoltStoreExecutor::new(&store);

    let err = run_turn_pipeline(ctx("pass_a", 1), &client, &journal, &mut executor)
        .await
        .expect_err("second failure is the named failure");
    assert!(matches!(err, PipelineError::ModelCall(_)), "{err:?}");
    assert_eq!(transport.requests().len(), 2, "exactly one retry, no more");
}

#[test]
fn schema_const_matches_game_system_doc() {
    // AC3 golden diff: the embedded schema is byte-identical to the body of
    // a ```json fenced block in the doc. Fences are located by content, not
    // by absolute line indices, so the test stays drift-proof across doc
    // line shifts (task 0014 T7); if either side changes, it fails.
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/game_system.md");
    let doc = fs::read_to_string(path).expect("game_system.md");
    let lines: Vec<&str> = doc.lines().collect();
    let mut fenced: Vec<String> = Vec::new();
    let mut body_start: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if let Some(start) = body_start {
            // Fences don't nest; the closing fence may carry no language tag.
            if trimmed.starts_with("```") {
                fenced.push(lines[start..i].join("\n"));
                body_start = None;
            }
        } else if trimmed.starts_with("```json") {
            body_start = Some(i + 1);
        }
    }
    assert!(
        fenced.iter().any(|body| body == SCENE_TRACKER_SCHEMA),
        "SCENE_TRACKER_SCHEMA is not byte-identical to any ```json \
         fenced block in game_system.md ({} json block(s) found)",
        fenced.len()
    );
}

#[test]
fn prompts_are_deterministic_and_carry_the_schema_and_handoff() {
    let mut c = ctx("pass_a", 1);
    let queued = QueuedTracker {
        pass_id: "pass_prev".to_string(),
        day: 2,
        tracker: SceneTracker::from_json(&tracker_value()).expect("valid fixture"),
    };
    c.queued_tracker = Some(queued.clone());

    // Determinism: same context ⇒ same prompt bytes (no wall clock).
    assert_eq!(
        tracker::prompt(&c).expect("tracker prompt"),
        tracker::prompt(&c).expect("tracker prompt")
    );
    assert_eq!(
        summary::prompt(&c).expect("summary prompt"),
        summary::prompt(&c).expect("summary prompt"),
        "summary prompt is deterministic"
    );

    let p = tracker::prompt(&c).expect("tracker prompt");
    assert!(p.contains(SCENE_TRACKER_SCHEMA), "schema embedded verbatim");
    assert!(p.contains("Previous tracker:"), "handoff fed forward (A2)");
    assert!(p.contains("the map"), "previous tracker content visible");
    assert!(
        summary::prompt(&c)
            .expect("summary prompt")
            .contains("hello"),
        "transcript in prompt"
    );

    // next_turn handoff: queued tracker rides along; scratch resets.
    let second = c.next_turn("pass_b", queued, 4, vec![ChatMsg::user("again")]);
    assert_eq!(second.pass_id, "pass_b");
    assert_eq!(second.day, 4);
    assert!(second.queued_tracker.is_some());
    assert!(second.summary_output.is_none());
    assert!(second.tracker_output.is_none());
    assert!(second.summary_prompt.is_none());
    assert!(second.tracker_prompt.is_none());
    assert_eq!(second.summary_call, c.summary_call, "call specs carry over");
}

#[tokio::test]
async fn corrupt_sidecar_recovers_via_bounded_reinvoke() {
    let tmp = TempStore::new("corrupt-1");
    let store = tmp.create();
    let jroot = TempRoot::new("corrupt-1");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    // Queue: run 1 (summary + tracker), then run 2's re-invoke response.
    let transport = Arc::new(FakeTransport::new(vec![
        json!({ "choices": [{ "message": { "content": summary_text() } }] }),
        json!({
            "choices": [{ "message": { "content": tracker_value().to_string() } }]
        }),
        json!({ "choices": [{ "message": { "content": "recovered summary" } }] }),
    ]));
    let client = client(transport.clone());
    let mut executor = DoltStoreExecutor::new(&store);
    run_turn_pipeline(ctx("pass_a", 3), &client, &journal, &mut executor)
        .await
        .expect("first run");

    // Corrupt the summary record (line 0); the tracker record stays valid.
    let path = sidecar(jroot.path(), "pass_a");
    let mut lines: Vec<String> = fs::read_to_string(&path)
        .expect("sidecar")
        .lines()
        .map(str::to_string)
        .collect();
    lines[0] = "{not json".to_string();
    fs::write(&path, lines.join("\n") + "\n").expect("rewrite sidecar");

    // Re-run the SAME pass id + transcript: step 0's lookup finds only the
    // garbage ⇒ Corrupt ⇒ bounded re-invoke (review F1); step 1 still
    // Reinjects. Fresh store: no chronicle PK collision (replay pattern).
    let tmp2 = TempStore::new("corrupt-2");
    let store2 = tmp2.create();
    let mut executor2 = DoltStoreExecutor::new(&store2);
    let journal2 = Journal::with_clock(jroot.path(), || "t1".to_string());
    let second = run_turn_pipeline(ctx("pass_a", 3), &client, &journal2, &mut executor2)
        .await
        .expect("corrupt sidecar recovers via re-invoke, not a hard failure");
    assert_eq!(transport.requests().len(), 3, "2 first-run + 1 re-invoke");
    assert_eq!(second.summary, "recovered summary", "fresh output wins");
    assert_eq!(second.tracker.location, "tavern");

    // Durability: the fresh record supersedes the garbage (last-valid-wins),
    // so a THIRD run Reinjects both steps with zero transport calls and no
    // new sidecar lines (append-only: the garbage line is kept).
    let tmp3 = TempStore::new("corrupt-3");
    let store3 = tmp3.create();
    let mut executor3 = DoltStoreExecutor::new(&store3);
    let journal3 = Journal::with_clock(jroot.path(), || "t2".to_string());
    let third = run_turn_pipeline(ctx("pass_a", 3), &client, &journal3, &mut executor3)
        .await
        .expect("recovered pass stays recoverable");
    assert_eq!(
        transport.requests().len(),
        3,
        "Reinject touches no transport"
    );
    assert_eq!(third.summary, "recovered summary");
    let text = fs::read_to_string(&path).expect("sidecar");
    assert_eq!(text.lines().count(), 3, "append-only: garbage kept");
}

#[tokio::test]
async fn corrupt_sidecar_reinvoke_is_bounded_then_named() {
    let tmp = TempStore::new("corrupt-bad");
    let store = tmp.create();
    let jroot = TempRoot::new("corrupt-bad");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    let transport = Arc::new(FakeTransport::new(responses()));
    let client1 = client(transport.clone());
    let mut executor = DoltStoreExecutor::new(&store);
    run_turn_pipeline(ctx("pass_a", 1), &client1, &journal, &mut executor)
        .await
        .expect("first run");

    // Corrupt the summary record, then re-run with a transport that fails
    // both the live call and its single bounded retry (A4): corruption
    // outlasting the bounded retry is a NAMED failure — never a loop.
    let path = sidecar(jroot.path(), "pass_a");
    let mut lines: Vec<String> = fs::read_to_string(&path)
        .expect("sidecar")
        .lines()
        .map(str::to_string)
        .collect();
    lines[0] = "garbage".to_string();
    fs::write(&path, lines.join("\n") + "\n").expect("rewrite sidecar");

    let failing = Arc::new(FakeTransport::with_statuses(vec![(500, json!({})); 2]));
    let client2 = client(failing.clone());
    let tmp2 = TempStore::new("corrupt-bad2");
    let store2 = tmp2.create();
    let mut executor2 = DoltStoreExecutor::new(&store2);
    let journal2 = Journal::with_clock(jroot.path(), || "t1".to_string());
    let err = run_turn_pipeline(ctx("pass_a", 1), &client2, &journal2, &mut executor2)
        .await
        .expect_err("corruption outlasting the retry is the named failure");
    assert!(matches!(err, PipelineError::ModelCall(_)), "{err:?}");
    assert_eq!(
        failing.requests().len(),
        2,
        "exactly the bounded attempts: call + one retry"
    );
}

/// Fixed pass-id corpus pinning the §1.2 word-segment grammar
/// (`^[a-z][a-z0-9_]*$`). Mirror source: flow/journal.rs:89-97
/// (`valid_pass_id`, private there), exercised behaviorally through the
/// pub `Journal::append` surface (`Err(InvalidPassId)`). T4 review F2:
/// the pipeline guard must agree with the journal guard on every shape.
const GRAMMAR_CORPUS: &[(&str, bool)] = &[
    ("pass_a", true),
    ("a", true), // single character
    ("a1_b", true),
    ("pass_", true),   // trailing underscore: legal per the grammar
    ("", false),       // empty
    ("_lead", false),  // leading underscore
    ("9abc", false),   // leading digit
    ("Pass A", false), // uppercase + space
    ("pass-a", false), // hyphen
    ("pass b", false), // space
    ("pass.b", false), // dot
    ("aé", false),     // non-ASCII
];

#[test]
fn pass_id_grammar_mirrors_the_journal_guard() {
    let jroot = TempRoot::new("grammar");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    for (id, expected) in GRAMMAR_CORPUS {
        // Pipeline guard == pinned classification.
        assert_eq!(valid_pass_id(id), *expected, "pipeline guard on {id:?}");
        // Journal guard (pub surface: append ⇒ Err(InvalidPassId)) agrees.
        let res = journal.append(&JournalRecord {
            pass_id: (*id).to_string(),
            step_seq: 0,
            profile_id: "p".to_string(),
            input_hash: "h".to_string(),
            output: Value::String("x".to_string()),
            model: "m".to_string(),
            timestamp: "t0".to_string(),
        });
        match (res, *expected) {
            (Ok(()), true) => {}
            (Err(JournalError::InvalidPassId { pass_id }), false) => {
                assert_eq!(pass_id, *id);
            }
            (other, _) => panic!("journal guard disagrees on {id:?}: {other:?}"),
        }
    }
}
