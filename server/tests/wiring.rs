//! 0009-T8a integration suite: the wiring core — the generalized
//! journal-aware exec helper (T4 contracts preserved through the new seam:
//! F1 Corrupt→absent, bounded re-invoke, Reinject zero-extra-transport),
//! the pipeline commit executor's chronicle `INSERT OR REPLACE` upsert
//! (D3/OQ-1 ruling: re-run of the SAME pass id on the SAME store replaces
//! rows instead of colliding on the PK), the A5 gm predicate (both
//! branches pinned), and the A6 named failures (ProfileUnresolved,
//! ReInvokeExhausted) reachable and named. Fully deterministic:
//! FakeTransport only, fixed journal clocks, no wall clock, no network.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::chronicle::{self, RecordFilter};
use serious_tavern::flow::{BadReason, GmDisposition, Journal, ModelCallEffect};
use serious_tavern::llm::{
    ChatMsg, EnvFn, FakeTransport, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::pipeline::{
    CallSpec, JournaledCall, PipelineCommitExecutor, PipelineError, TurnContext,
    exec_journaled_call, gm_disposition_for_discard, pipeline_bad_obs_predicate, run_turn_pipeline,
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
            "st-wire-{}-{}-{}.doltlite",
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
            "st-wire-journal-{}-{}-{}",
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

/// Rebuild the call bindings from a recorded observation (the journal
/// record IS the binding source — AC8): the helper's Reinject/ReInvoke
/// identity keys on exactly these fields.
fn call_from_record(rec: &serious_tavern::flow::JournalRecord) -> ModelCallEffect {
    ModelCallEffect {
        profile_id: rec.profile_id.clone(),
        input_hash: rec.input_hash.clone(),
        model: rec.model.clone(),
    }
}

fn all_rows(store: &Store) -> Vec<serious_tavern::chronicle::ChronicleRecord> {
    chronicle::query(
        store,
        &RecordFilter {
            day: None,
            day_range: None,
            scope: None,
            rtype: None,
            visibility: None,
        },
        None,
    )
    .expect("query")
}

/// THE OQ-1 pin (D3/A1 ruling): re-running the SAME pass id against the
/// SAME store uses `INSERT OR REPLACE` keyed `{pass_id}#{step_seq}` on the
/// pipeline executor's commit path — rows are REPLACED, never colliding on
/// the PK (the old fresh-store workaround is gone). The re-run Reinjects
/// (same transcript ⇒ same prompt ⇒ same input hash), so the replaced rows
/// carry the new day with zero extra transport calls.
#[tokio::test]
async fn chronicle_rerun_same_pass_id_upserts_not_collides() {
    let tmp = TempStore::new("upsert");
    let store = tmp.create();
    let jroot = TempRoot::new("upsert");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    let transport = Arc::new(FakeTransport::new(responses()));
    let client = client(transport.clone());

    // Run 1: pass_a on day 3 through the pipeline commit executor.
    let mut executor = DoltStoreExecutor::new(&store);
    let mut commit = PipelineCommitExecutor::new(&mut executor);
    let first = run_turn_pipeline(ctx("pass_a", 3), &client, &journal, &mut commit)
        .await
        .expect("first run");
    assert_eq!(first.summary, summary_text());
    store.checkpoint("pass_a", "barrier").expect("checkpoint 1");

    let after_first = all_rows(&store);
    assert_eq!(after_first.len(), 2, "summary + tracker records");
    for row in &after_first {
        assert_eq!(row.day, 3);
    }

    // Run 2: SAME pass id, SAME transcript (⇒ Reinject), day 7.
    let mut executor2 = DoltStoreExecutor::new(&store);
    let mut commit2 = PipelineCommitExecutor::new(&mut executor2);
    let second = run_turn_pipeline(ctx("pass_a", 7), &client, &journal, &mut commit2)
        .await
        .expect("re-run upserts instead of colliding on the PK");
    assert_eq!(second.summary, summary_text(), "Reinject reuses output");
    store
        .checkpoint("pass_a", "barrier2")
        .expect("checkpoint 2");

    let after_second = all_rows(&store);
    assert_eq!(
        after_second.len(),
        2,
        "upsert replaces: no duplicate rows, no PK collision"
    );
    for row in &after_second {
        assert_eq!(row.day, 7, "replaced rows carry the re-run's day");
    }
    assert_eq!(
        transport.requests().len(),
        2,
        "Reinject touches no transport on the re-run"
    );
    let text = fs::read_to_string(sidecar(jroot.path(), "pass_a")).expect("sidecar");
    assert_eq!(text.lines().count(), 2, "Reinject appends nothing");
}

/// The generalized helper Reinjects a hash-matched record: cached output
/// verbatim, ZERO extra transport calls, no new sidecar line (idempotent;
/// the T4 contract preserved through the new seam).
#[tokio::test]
async fn helper_reinject_reuses_output_without_transport() {
    let tmp = TempStore::new("reinject");
    let store = tmp.create();
    let jroot = TempRoot::new("reinject");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    let transport = Arc::new(FakeTransport::new(responses()));
    let client = client(transport.clone());
    let mut executor = DoltStoreExecutor::new(&store);
    let mut commit = PipelineCommitExecutor::new(&mut executor);
    run_turn_pipeline(ctx("pass_a", 3), &client, &journal, &mut commit)
        .await
        .expect("first run");
    assert_eq!(transport.requests().len(), 2);

    // The recorded observation IS the binding source (AC8).
    let rec = journal
        .lookup("pass_a", 0)
        .expect("lookup")
        .expect("record exists");
    let call = call_from_record(&rec);

    let out = exec_journaled_call(
        &journal,
        &client,
        &registry(),
        &JournaledCall {
            pass_id: "pass_a",
            step_seq: 0,
            role: Role::Summarization,
            prompt: "unused on Reinject",
            call: &call,
        },
    )
    .await
    .expect("Reinject succeeds");
    assert_eq!(
        out,
        rec.output.as_str().expect("string output"),
        "cached output verbatim"
    );
    assert_eq!(
        transport.requests().len(),
        2,
        "Reinject makes zero transport calls"
    );
    let text = fs::read_to_string(sidecar(jroot.path(), "pass_a")).expect("sidecar");
    assert_eq!(text.lines().count(), 2, "no new append (idempotent)");
}

/// F1 through the generalized helper: a Corrupt lookup maps to "absent"
/// ⇒ bounded ReInvoke (never a hard failure); the fresh record supersedes
/// the garbage (last-valid-wins), append-only keeps the bad line.
#[tokio::test]
async fn helper_corrupt_sidecar_maps_to_absent_and_reinvokes() {
    let tmp = TempStore::new("corrupt-helper");
    let store = tmp.create();
    let jroot = TempRoot::new("corrupt-helper");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    // Queue: run 1 (summary + tracker), then the re-invoke response.
    let transport = Arc::new(FakeTransport::new(vec![
        json!({ "choices": [{ "message": { "content": summary_text() } }] }),
        json!({
            "choices": [{ "message": { "content": tracker_value().to_string() } }]
        }),
        json!({ "choices": [{ "message": { "content": "recovered summary" } }] }),
    ]));
    let client = client(transport.clone());
    let mut executor = DoltStoreExecutor::new(&store);
    let mut commit = PipelineCommitExecutor::new(&mut executor);
    run_turn_pipeline(ctx("pass_a", 3), &client, &journal, &mut commit)
        .await
        .expect("first run");

    // Capture step 0's bindings, then corrupt its sidecar line.
    let rec = journal
        .lookup("pass_a", 0)
        .expect("lookup")
        .expect("record exists");
    let call = call_from_record(&rec);
    let path = sidecar(jroot.path(), "pass_a");
    let mut lines: Vec<String> = fs::read_to_string(&path)
        .expect("sidecar")
        .lines()
        .map(str::to_string)
        .collect();
    lines[0] = "{not json".to_string();
    fs::write(&path, lines.join("\n") + "\n").expect("rewrite sidecar");

    let out = exec_journaled_call(
        &journal,
        &client,
        &registry(),
        &JournaledCall {
            pass_id: "pass_a",
            step_seq: 0,
            role: Role::Summarization,
            prompt: "re-invoke prompt",
            call: &call,
        },
    )
    .await
    .expect("corrupt maps to absent: bounded re-invoke, not a hard failure");
    assert_eq!(out, "recovered summary", "fresh output wins");
    assert_eq!(
        transport.requests().len(),
        3,
        "2 first-run + 1 re-invoke (bounded)"
    );
    let text = fs::read_to_string(&path).expect("sidecar");
    assert_eq!(
        text.lines().count(),
        3,
        "append-only: garbage line kept, fresh record appended"
    );
}

/// A6/D5 branch 1: an unresolvable role is the NAMED ProfileUnresolved
/// failure, surfaced BEFORE any transport call — never a silent fallback,
/// never burned through the bounded retry path.
#[tokio::test]
async fn profile_unresolved_is_named_before_any_transport_call() {
    let jroot = TempRoot::new("unresolved");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    let transport = Arc::new(FakeTransport::new(vec![]));
    let client = client(transport.clone());
    let reg = registry(); // wires Summarization + SceneTracker only

    let call = ModelCallEffect {
        profile_id: "p".to_string(),
        input_hash: "h".to_string(),
        model: "m".to_string(),
    };
    let err = exec_journaled_call(
        &journal,
        &client,
        &reg,
        &JournaledCall {
            pass_id: "pass_a",
            step_seq: 0,
            // Narration has no wiring in the fixture registry.
            role: Role::Narration,
            prompt: "prompt",
            call: &call,
        },
    )
    .await
    .expect_err("unresolvable role is a named failure");
    assert!(
        matches!(err, PipelineError::ProfileUnresolved { role } if role == Role::Narration),
        "{err:?}"
    );
    assert!(
        err.to_string().contains("narration"),
        "named per §9.1: {err}"
    );
    assert!(
        transport.requests().is_empty(),
        "resolution fails pre-transport"
    );
}

/// A6/D5 branch 2 + A4: the generalized helper's bounded re-invoke path
/// exhausts its single retry ⇒ the NAMED ReInvokeExhausted failure (the T4
/// driver keeps its own ModelCall mapping — pinned separately in
/// pipeline.rs::bounded_retry_second_failure_is_named).
#[tokio::test]
async fn reinvoke_exhausted_is_named_and_bounded() {
    let jroot = TempRoot::new("exhausted");
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    // Both the call and its single retry fail (A4 bounded-1).
    let transport = Arc::new(FakeTransport::with_statuses(vec![(500, json!({})); 2]));
    let client = client(transport.clone());
    let reg = registry();

    let call = ModelCallEffect {
        profile_id: "p".to_string(),
        input_hash: "h".to_string(),
        model: "m".to_string(),
    };
    let err = exec_journaled_call(
        &journal,
        &client,
        &reg,
        &JournaledCall {
            pass_id: "pass_a",
            step_seq: 0,
            role: Role::Summarization,
            prompt: "prompt",
            call: &call,
        },
    )
    .await
    .expect_err("exhausted bounded path is the named failure");
    assert!(matches!(err, PipelineError::ReInvokeExhausted), "{err:?}");
    assert_eq!(
        transport.requests().len(),
        2,
        "exactly one retry, no more (A4)"
    );
    // Nothing journaled on failure: the pass never produced an observation.
    assert!(!sidecar(jroot.path(), "pass_a").exists(), "no sidecar");
}

/// A5/D4: the gm predicate pins BOTH branches — pipeline-emitted
/// observations use the TRUE predicate (a load-bearing discard raises a GM
/// corrective chronicle event); foreign observations keep the DEFAULT false
/// (silent discard + re-invoke, never GM-corrective).
#[test]
fn gm_predicate_pins_both_branches() {
    // A5 wiring: pipeline-emitted ⇒ true predicate; foreign ⇒ default false.
    assert!(pipeline_bad_obs_predicate(true));
    assert!(!pipeline_bad_obs_predicate(false));

    // Branch 1: pipeline-emitted + committed downstream ⇒ load-bearing
    // discard ⇒ GM corrective chronicle event (D4).
    assert_eq!(
        gm_disposition_for_discard("pass_a", 0, BadReason::Corrupt, true, true),
        GmDisposition::GmCorrective
    );
    // Branch 2: foreign observation ⇒ default false ⇒ silent discard +
    // re-invoke, even with committed downstream state.
    assert_eq!(
        gm_disposition_for_discard("pass_a", 0, BadReason::Corrupt, false, true),
        GmDisposition::DiscardReinvoke
    );
    // Load-bearing requires committed downstream state: a pipeline-emitted
    // observation with nothing downstream committed stays silent.
    assert_eq!(
        gm_disposition_for_discard("pass_a", 0, BadReason::Stale, true, false),
        GmDisposition::DiscardReinvoke
    );
}
