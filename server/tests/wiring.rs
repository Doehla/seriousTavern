//! 0009-T8a integration suite: the wiring core — the generalized
//! journal-aware exec helper (T4 contracts preserved through the new seam:
//! F1 Corrupt→absent, bounded re-invoke, Reinject zero-extra-transport),
//! the pipeline commit executor's chronicle `INSERT OR REPLACE` upsert
//! (D3/OQ-1 ruling: re-run of the SAME pass id on the SAME store replaces
//! rows instead of colliding on the PK), the A5 gm predicate (both
//! branches pinned), and the A6 named failures (ProfileUnresolved,
//! ReInvokeExhausted) reachable and named. Fully deterministic:
//! FakeTransport only, fixed journal clocks, no wall clock, no network.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::assembly::AssemblyInputs;
use serious_tavern::campaign::sha256_hex;
use serious_tavern::chronicle::{self, RecordFilter, Visibility};
use serious_tavern::flow::{BadReason, GmDisposition, Journal, ModelCallEffect};
use serious_tavern::llm::{
    ChatMsg, EnvFn, FakeTransport, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::memory::{
    SummaryRecord, UnitKind, create_summary, list_embeddings, list_summaries, put_embedding,
};
use serious_tavern::pipeline::{
    CallSpec, JournaledCall, PipelineCommitExecutor, PipelineError, TurnContext, assemble_phase,
    exec_journaled_call, finalize_discarded_observation, gm_disposition_for_discard,
    pipeline_bad_obs_predicate, resolve_role_profile, run_turn_pipeline, run_wired_turn,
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

// --- 0009-T8b: the wired-turn orchestrator (D1 full-turn composition) -------

/// Assembly inputs for a wired turn: role Summarization — wired in the
/// fixture registry to profile "p"/model "m" — and BOTH default-template
/// slots filled. The Summarization template declares `scene_tracker` +
/// `pc_state`; `scene_tracker` is only automatic with a queued tracker,
/// so both ride `slot_values` (assembly refuses unfilled slots — D-2).
fn wired_inputs(scope: Option<&str>) -> AssemblyInputs {
    let mut slot_values = BTreeMap::new();
    slot_values.insert(
        "scene_tracker".to_string(),
        "dusk, tavern, rain".to_string(),
    );
    slot_values.insert(
        "pc_state".to_string(),
        "healthy, carrying a map".to_string(),
    );
    AssemblyInputs {
        config_name: "narration".to_string(),
        role: Role::Summarization,
        audience: Visibility::Gm,
        day: 7,
        scope: scope.map(str::to_string),
        slot_values,
        queued_tracker: None,
        authoritative: vec![],
        recall_items: vec![],
    }
}

/// Seed one embedded tier-1 summary in scope "turn" — the T5 recall
/// precedent: summary row + embedding + matching scope ⇒ a ranked
/// Episodic item (scene_bias CURRENT lifts the score off the 0.0
/// retrieval floor).
fn seed_recall_summary(store: &Store) {
    let content = "the tavern brawl of day 6";
    let hash = sha256_hex(content.as_bytes());
    create_summary(
        store,
        &SummaryRecord {
            summary_id: "s1".to_string(),
            tier: 1,
            scope: Some("turn".to_string()),
            content: content.to_string(),
            content_hash: hash.clone(),
            source_ids: vec![],
            day: 7,
        },
    )
    .expect("create_summary");
    put_embedding(store, UnitKind::Summary, "s1", &hash, &[0.5, 0.5]).expect("put_embedding");
}

/// The V2 snapshot: every store surface the assemble pass could touch
/// (chronicle rows, summary rows, embeddings of both unit kinds).
fn store_snapshot(store: &Store) -> String {
    format!(
        "{:?}|{:?}|{:?}|{:?}",
        all_rows(store),
        list_summaries(store, None, None).expect("list_summaries"),
        list_embeddings(store, UnitKind::Lore).expect("list_embeddings lore"),
        list_embeddings(store, UnitKind::Summary).expect("list_embeddings summary"),
    )
}

/// Pin (a): the wired turn composes recall → assembly → pipeline →
/// turn-end compaction in ONE call — exactly the pipeline's two
/// transport calls, the seeded recall surface rides through, and the
/// turn's VERBATIM summary lands in tier-1 memory with the turn's
/// chronicle ids as sources.
#[tokio::test]
async fn wired_turn_composes_recall_assembly_pipeline_and_compaction() {
    let store_ts = TempStore::new("wired-e2e");
    let store = store_ts.create();
    let jroot = TempRoot::new("wired-e2e");
    let transport = Arc::new(FakeTransport::new(responses()));
    let client = client(transport.clone());
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());
    seed_recall_summary(&store);

    let report = run_wired_turn(
        &store,
        &client,
        &journal,
        &registry(),
        "wired_e2e",
        wired_inputs(Some("turn")),
        vec![ChatMsg::user("hello"), ChatMsg::assistant("hi")],
    )
    .await
    .expect("wired turn");

    // The pipeline is the ONLY transport user: summary + tracker calls.
    assert_eq!(transport.requests().len(), 2, "two pipeline calls, no more");
    assert_eq!(report.turn.summary, summary_text(), "summary verbatim");

    // The seeded recall surface rode recall → assembly.
    assert!(
        report
            .recall_items
            .iter()
            .any(|i| i.unit_kind == UnitKind::Summary && i.id == "s1"),
        "seeded summary surfaced through recall: {:?}",
        report.recall_items
    );
    assert_eq!(report.assembled.sections.len(), 3, "all three layers");

    // Turn-end compaction: EXACTLY ONE promotion — verbatim text, the
    // turn's chronicle ids as tier-1 sources (pin (e)).
    assert_eq!(report.compaction.promoted, 1);
    assert_eq!(report.compaction.skipped, 0);
    let rows = list_summaries(&store, Some(1), None).expect("list_summaries");
    let promoted = rows
        .iter()
        .find(|r| r.summary_id == "wired_e2e#0")
        .expect("promoted tier-1 row");
    assert_eq!(promoted.content, summary_text(), "verbatim promotion");
    assert_eq!(
        promoted.source_ids,
        vec!["wired_e2e#0".to_string(), "wired_e2e#1".to_string()],
        "tier-1 sources are the turn's chronicle ids"
    );

    // The pipeline's chronicle surface is the only write surface.
    assert_eq!(all_rows(&store).len(), 2, "summary + tracker rows only");
}

/// Pin (b): replaying the SAME wired turn (same journal + pass id)
/// Reinjects both pipeline calls — zero extra transport across the
/// WHOLE turn — and the second turn-end promotion hits the D-4
/// content-hash gate (skipped, zero writes; pin (e) once-per-turn).
#[tokio::test]
async fn wired_turn_replay_reinjects_with_zero_extra_transport() {
    let store_ts = TempStore::new("wired-replay");
    let store = store_ts.create();
    let jroot = TempRoot::new("wired-replay");
    let transport = Arc::new(FakeTransport::new(responses()));
    let client = client(transport.clone());
    let journal = Journal::with_clock(jroot.path(), || "t0".to_string());

    let transcript = || vec![ChatMsg::user("hello"), ChatMsg::assistant("hi")];
    let first = run_wired_turn(
        &store,
        &client,
        &journal,
        &registry(),
        "wired_replay",
        wired_inputs(None),
        transcript(),
    )
    .await
    .expect("first wired turn");
    assert_eq!(transport.requests().len(), 2);
    assert_eq!(first.compaction.promoted, 1);

    let second = run_wired_turn(
        &store,
        &client,
        &journal,
        &registry(),
        "wired_replay",
        wired_inputs(None),
        transcript(),
    )
    .await
    .expect("replayed wired turn");
    assert_eq!(
        transport.requests().len(),
        2,
        "Reinject: zero extra transport on the replay"
    );
    assert_eq!(
        second.turn.summary,
        summary_text(),
        "Reinject reuses output"
    );

    // Promotion ran exactly once per turn: the replay is a no-op.
    assert_eq!(second.compaction.promoted, 0);
    assert_eq!(second.compaction.skipped, 1, "content-hash gate");
    let rows = list_summaries(&store, Some(1), None).expect("list_summaries");
    assert_eq!(rows.len(), 1, "one promoted row, no duplicates");
    assert_eq!(rows[0].content, summary_text());
    assert_eq!(all_rows(&store).len(), 2, "upsert replace, no duplicates");
}

/// Pin (c) / V2: the assemble pass writes NOTHING — every store
/// surface (chronicle, summaries, embeddings) is unchanged across an
/// assemble call over a seeded store.
#[test]
fn assemble_phase_leaves_the_store_unchanged() {
    let store_ts = TempStore::new("v2-pin");
    let store = store_ts.create();
    seed_recall_summary(&store); // something real for assembly to READ

    let before = store_snapshot(&store);
    let assembled = assemble_phase(&store, "v2_pin", wired_inputs(Some("turn"))).expect("assemble");
    assert_eq!(assembled.sections.len(), 3);
    assert_eq!(
        store_snapshot(&store),
        before,
        "assemble writes nothing (V2)"
    );
}

/// Pin (d): a role unresolvable through BOTH legs (no template
/// `profile` binding, no registry wiring) is the NAMED refusal
/// [`PipelineError::ProfileUnresolved`]; a wired role resolves
/// through the role-wiring leg.
#[test]
fn unresolvable_role_is_the_named_profile_refusal() {
    let store_ts = TempStore::new("profile-pin");
    let store = store_ts.create();
    let reg = registry();

    let err = resolve_role_profile(&store, &reg, "narration", Role::Narration)
        .expect_err("Narration is unwired in the fixture registry");
    assert!(
        matches!(err, PipelineError::ProfileUnresolved { role } if role == Role::Narration),
        "named refusal: {err:?}"
    );

    let ok = resolve_role_profile(&store, &reg, "narration", Role::Summarization)
        .expect("Summarization is wired");
    assert_eq!(ok, ("p".to_string(), "m".to_string()), "role-wiring leg");
}

/// Pin (f) / A5: the wired turn's finalize seam consumes discards
/// with `pipeline_emitted = true` — a load-bearing discard (committed
/// downstream) raises the GM corrective chronicle row, while a
/// non-load-bearing discard stays silent (the journal machinery owns
/// the bounded re-invoke).
#[test]
fn a5_finalize_emits_gm_corrective_only_when_load_bearing() {
    let store_ts = TempStore::new("a5-pin");
    let store = store_ts.create();

    // Committed downstream + pipeline-emitted ⇒ load-bearing ⇒
    // GmCorrective + a gm_corrective row. A false predicate could
    // never reach GmCorrective with committed state — this is the
    // `pipeline_emitted = true` pin.
    let disp = finalize_discarded_observation(&store, "a5_pin", 7, 42, BadReason::Corrupt, true)
        .expect("finalize");
    assert_eq!(disp, GmDisposition::GmCorrective);
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].rtype, "gm_corrective");
    assert_eq!(rows[0].step_seq, 42);

    // Nothing committed downstream ⇒ silent discard + re-invoke.
    let quiet = finalize_discarded_observation(&store, "a5_pin", 7, 43, BadReason::Stale, false)
        .expect("finalize 2");
    assert_eq!(quiet, GmDisposition::DiscardReinvoke);
    assert_eq!(all_rows(&store).len(), 1, "silent discard writes nothing");
}
