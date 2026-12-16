//! 0010-T3b integration suite: the multi-day batch driver
//! (`run_skip_window`). Test 1 pins the happy path: a five-day skip
//! window from day 0 commits exactly five deterministic per-day
//! checkpoint refs (`save.checkpoint.sim-tick-d1..d5`), ONE journaled
//! Simulation call per day, the day-fact rows `{pass_id}#2`/`#5` with
//! the tick's provenance split, and the calendar post-condition (day 5).
//! Test 2 pins mid-window failure + convergence: a 500 on day 3 loses
//! ONLY day 3 (refs for days < 3, calendar at day 2, no partial state),
//! and a rerun of the SAME window resumes from the registry anchor and
//! converges to a clean-run twin store's state (commit hashes excluded —
//! they differ across DB files by construction). Test 3 pins
//! idempotence: rerunning a fully-committed window is a no-op success —
//! zero new rows/refs/summaries, no calendar advance, zero transport
//! calls. Test 4 (0010-T5 §5 item 5) pins the LOD seam: the manifest
//! rides the day report's RETURN value while the pinned day-fact rows
//! stay byte-identical. Test 5 (0010-T6 part B2, design §5 test 3)
//! pins the batch/tick identity: the same day under the batch day-unit
//! produces a byte-identical `sim.day_start` row (payload incl.
//! `bookkeeping`) to the tick path. Fully deterministic: FakeTransport
//! only, fixed journal clocks, no wall clock, no network
//! (simulation_tick.rs precedent).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::beliefs::{BeliefStance, BeliefSubject, create_belief};
use serious_tavern::calendar::{Date, get_current_day, init_play_state};
use serious_tavern::characters::{Provenance as CharacterProvenance, create_character};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter, Visibility};
use serious_tavern::edges::create_edge;
use serious_tavern::flow::{FlowError, Journal, JournalRecord};
use serious_tavern::ids::EntityId;
use serious_tavern::items::{Provenance as ItemProvenance, create_catalog_item, create_owned_item};
use serious_tavern::llm::{
    EnvFn, FakeTransport, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::memory::{SummaryRecord, list_summaries};
use serious_tavern::orgs::{CohesionInputs, OrgStructure, Provenance as OrgProvenance, create_org};
use serious_tavern::pipeline::PipelineError;
use serious_tavern::prompt_config::resolve;
use serious_tavern::reputation::create_rep;
use serious_tavern::simulation::{
    BatchReport, Disposition, LodTier, day_checkpoint_ref, run_day_tick, run_skip_window,
    tick_pass_id,
};
use serious_tavern::store::Store;
use serious_tavern::store::refs::RefKind;
use serious_tavern::store::{EventRecord, create_event, delete_event};
use serious_tavern::threads::{
    ObjectiveCondition, ThreadDeadline, ThreadStatus, append_thread_progress, create_thread,
};
/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule);
/// copied from tests/simulation_tick.rs with the `st-simbatch-` prefix.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-simbatch-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        let _ = fs::remove_file(&path);
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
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

/// Test-scoped temp journal root (simulation_tick.rs TempRoot pattern):
/// unique per test, removed on drop.
struct TempRoot {
    dir: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "st-simbatch-journal-{}-{}-{}",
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
// --- fixtures ----------------------------------------------------------------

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

/// One profile "p" wired to the Simulation role (the batch's only role);
/// FakeTransport ignores the URL, so the endpoint is a placeholder
/// (simulation_tick.rs registry pattern).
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
    config.roles.insert(Role::Simulation, "p".to_string());
    Arc::new(Registry::new(config).expect("registry"))
}

fn client(transport: Arc<FakeTransport>) -> LlmClient {
    LlmClient::with_env(env_from(&[("TEST_KEY", "secret")]), registry(), transport)
}

/// Fixed journal clock (deterministic timestamps — no wall clock).
fn journal_at(root: &Path) -> Journal {
    Journal::with_clock(root, || "t0".to_string())
}

/// The prompt-config name under test: a fresh store holds no override
/// row, so `prompt_config::resolve` falls back to the default
/// Simulation template — any name resolves identically.
const CONFIG_NAME: &str = "default";

const RULES: &str = "The world reacts; nothing is free.";
const PC_STATE: &str = "PC: one hooded traveler, low supplies.";

fn pc() -> EntityId {
    EntityId::parse("char.pc.hero").expect("valid fixture id")
}

/// Distinct narrative per day: the content-hash idempotency gate must
/// never conflate two days' summaries, and the journaled input hash
/// keys on the day (the calendar_date slot), never on commit hashes.
fn narrative(day: i64) -> String {
    format!("Day {day}: the road runs quiet; a hooded stranger watches from the pines.")
}

/// Canned chat shape (wiring.rs pattern): choices[0].message.content.
fn response(day: i64) -> Value {
    json!({ "choices": [{ "message": { "content": narrative(day) } }] })
}

/// The expected journal sidecar path for a pass.
fn sidecar(root: &Path, pass_id: &str) -> PathBuf {
    root.join(format!("{pass_id}.jsonl"))
}
fn all_rows(store: &Store) -> Vec<ChronicleRecord> {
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

/// COUNT through a raw engine connection (committed state only —
/// chronicle.rs:53-61 pattern): proves the checkpoint barrier actually
/// committed, not merely staged.
fn raw_count(path: &Path, count_sql: &str) -> i64 {
    use doltlite::Connection;
    let conn = Connection::open(path).expect("raw open");
    conn.query_row(count_sql, &[])
        .expect("count")
        .and_then(|row| row.get(0).and_then(|v| v.as_i64()))
        .expect("integer count")
}

/// The committed chronicle row ids of one pass, in step order (the
/// `{pass_id}#{step_seq}` PKs — raw read of COMMITTED state).
fn pass_row_ids(path: &Path, pass_id: &str) -> Vec<String> {
    use doltlite::{Connection, Value as DoltValue};
    let conn = Connection::open(path).expect("raw open");
    conn.query(
        "SELECT id FROM chronicle WHERE pass_id = ? ORDER BY step_seq",
        &[DoltValue::Text(pass_id.to_string())],
    )
    .expect("pass rows")
    .iter()
    .map(|row| {
        row.get(0)
            .and_then(|v| v.as_str())
            .expect("text id")
            .to_string()
    })
    .collect()
}

/// The two pinned chronicle ids of one batched day (steps 2/5 — the
/// day facts; the tick's step-4/6 rows are per-tick artifacts, §2.1).
fn expected_ids(pass_id: &str) -> Vec<String> {
    vec![format!("{pass_id}#2"), format!("{pass_id}#5")]
}

/// The deterministic checkpoint ref name for a day, as a plain string
/// (the `save.checkpoint.sim-tick-d<day>` slug).
fn ref_name(day: i64) -> String {
    day_checkpoint_ref(day)
        .expect("day ref")
        .as_str()
        .to_string()
}

/// The committed-ref names of a store, as a set (the registry probe).
fn ref_names(store: &Store) -> BTreeSet<String> {
    store
        .list_refs(Some(RefKind::Checkpoint))
        .expect("list refs")
        .iter()
        .map(|r| r.name.as_str().to_string())
        .collect()
}

/// One skip-window run through the driver (the brief-pinned 10-arg
/// surface).
async fn skip(
    store: &Store,
    client: &LlmClient,
    journal: &Journal,
    registry: &Registry,
    start: i64,
    end: i64,
) -> BatchReport {
    run_skip_window(
        store,
        client,
        journal,
        registry,
        start,
        end,
        CONFIG_NAME,
        &pc(),
        RULES,
        PC_STATE,
    )
    .await
    .expect("run_skip_window")
}

/// The T9b pause variant of [`skip`]: a player-facing schedule item
/// (§1e) makes the sweep's step 8 ride `RequestApproval` LAST ⇒ the
/// runner pauses ⇒ the invocation terminates with the NAMED Paused
/// error (pause = signal, not gate — simulation_tick.rs's
/// reconcile-pause precedent). The error is pinned HERE so every call
/// site stays a one-liner. The 8 sweep rows RIDE THE WORKING SET: the
/// wiring upsert path absorbs them into the store connection's open
/// transaction, and the pause skips the commit barrier (batch.rs
/// :1696-1707) — so they are visible via the store handle (`all_rows`)
/// but NOT to a raw fresh-connection read (`pass_row_ids`).
/// `resume_step` is the RUNNER index (7); the schedule row is step 8.
async fn skip_paused(
    store: &Store,
    client: &LlmClient,
    journal: &Journal,
    registry: &Registry,
    start: i64,
    end: i64,
) {
    let result = run_skip_window(
        store,
        client,
        journal,
        registry,
        start,
        end,
        CONFIG_NAME,
        &pc(),
        RULES,
        PC_STATE,
    )
    .await;
    let PipelineError::StageFailed(FlowError::StageFailed { step, message }) =
        result.expect_err("the player-facing schedule item pauses the sweep")
    else {
        panic!("the Paused outcome rides the named window_sweep stage failure");
    };
    assert_eq!(step, "window_sweep");
    assert_eq!(
        message, "sweep paused at step 7",
        "resume_step = the RUNNER index (7); the schedule row is step 8"
    );
}

/// The committed-state fingerprint for cross-store convergence
/// comparison: refs, chronicle rows, tier-1 summaries, calendar. Commit
/// hashes are excluded by construction — they differ across two DB
/// files (the simulation_tick.rs test-4 precedent).
#[derive(PartialEq, Debug)]
struct Fingerprint {
    refs: BTreeSet<String>,
    rows: Vec<ChronicleRecord>,
    summaries: Vec<SummaryRecord>,
    calendar: Option<i64>,
}

fn fingerprint(store: &Store) -> Fingerprint {
    Fingerprint {
        refs: ref_names(store),
        rows: all_rows(store),
        summaries: list_summaries(store, Some(1), None).expect("list summaries"),
        calendar: get_current_day(store).expect("current day"),
    }
}
// --- test 1: a five-day skip window commits five deterministic days ----

#[tokio::test]
async fn skip_five_days_yields_five_deterministic_checkpoints() {
    let tmp = TempStore::new("five-day");
    let store = tmp.create();
    let jroot = TempRoot::new("five-day");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new((1..=5i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    // From day 0, skip [1, 5] — one batched invocation.
    let report = skip(&store, &client, &journal, &registry, 1, 5).await;

    // Report shape: the requested window, one ascending entry per day,
    // the sweep marker ran.
    assert_eq!(report.start_day, 1);
    assert_eq!(report.end_day, 5);
    assert!(report.sweep_ran);
    assert_eq!(report.days.len(), 5);

    // Exactly ONE journaled Simulation call per day — nothing else
    // reaches the model (the sweep is pure, §2.2).
    assert_eq!(transport.requests().len(), 5);

    // Calendar post-condition (§3): the window ends at day 5.
    assert_eq!(get_current_day(&store).expect("current day"), Some(5));

    // Exactly 5 checkpoint refs with deterministic slugs, no strays.
    let refs = store
        .list_refs(Some(RefKind::Checkpoint))
        .expect("list refs");
    let expected: BTreeSet<String> = (1..=5i64).map(ref_name).collect();
    assert_eq!(ref_names(&store), expected);
    assert_eq!(refs.len(), 5);
    // Pin the production derivation against hardcoded literals: a
    // regression in the slug shape would otherwise silently rewrite the
    // expected set used by the committed-state comparison above.
    for day in 1..=5i64 {
        assert_eq!(
            day_checkpoint_ref(day).expect("day ref").as_str(),
            format!("save.checkpoint.sim-tick-d{day}")
        );
    }
    for (idx, day_report) in report.days.iter().enumerate() {
        let day = idx as i64 + 1;
        let pass_id = tick_pass_id(day).expect("tick pass id");
        // Report shape: day ownership + the deterministic ref + the
        // day-fact row ids + the verbatim model output.
        assert_eq!(day_report.pass_id, pass_id);
        assert_eq!(day_report.day, day);
        assert_eq!(
            day_report.checkpoint.ref_name,
            day_checkpoint_ref(day).expect("day ref")
        );
        assert_eq!(day_report.chronicle_ids, expected_ids(&pass_id));
        assert_eq!(day_report.simulated_output, narrative(day));
        assert!(
            day_report.promoted,
            "day {day} must promote a tier-1 summary"
        );

        // Committed rows: exactly the two pinned day-fact ids, in order.
        assert_eq!(pass_row_ids(tmp.path(), &pass_id), expected_ids(&pass_id));

        // Exactly ONE journal observation per day, keyed (pass, 3) —
        // the sidecar holds the record verbatim.
        let path = sidecar(jroot.path(), &pass_id);
        let text = fs::read_to_string(&path).expect("sidecar exists");
        let records: Vec<JournalRecord> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<JournalRecord>(line).expect("valid record"))
            .collect();
        assert_eq!(records.len(), 1, "exactly one journaled observation");
        assert_eq!(records[0].pass_id, pass_id);
        assert_eq!(records[0].step_seq, 3);
        assert_eq!(records[0].output.as_str(), Some(narrative(day).as_str()));
    }
    // Row content pins: 18 rows (2 × 5 day rows + the 8 window-sweep
    // rows: bookkeeping steps 1/2 + T7 steps 3/4 + T8 steps 5/6/7 +
    // T9 step 8), each day row on its own day. The sweep rows carry
    // the window-scoped pass id (pinned literal — the same discipline
    // as the ref-name pins above).
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 18);
    for row in &rows {
        assert!(
            row.pass_id == "sim_sweep_d1_d5"
                || row.pass_id == tick_pass_id(row.day).expect("tick pass id"),
            "unexpected pass_id {}",
            row.pass_id
        );
        assert_eq!(row.scope, "simulation");
        assert_eq!(row.visibility, Visibility::Gm);
    }
    // Provenance split (the tick's contract): the derived boundary row
    // is Authored; the model-derived summary row is Simulated.
    for row in rows.iter().filter(|r| r.rtype == "sim.day_start") {
        assert_eq!(row.provenance, Provenance::Authored);
    }
    for row in rows.iter().filter(|r| r.rtype == "sim.summary") {
        assert_eq!(row.provenance, Provenance::Simulated);
    }
    // Day-fact payload pins: the boundary carries the day window + its
    // (empty) event pre-read; the summary carries the model output
    // VERBATIM. The barriers committed: a raw reader sees all 18 rows
    // (the day rows + the committed window-sweep rows).
    for day in 1..=5i64 {
        let start_row = rows
            .iter()
            .find(|r| r.day == day && r.rtype == "sim.day_start")
            .expect("day_start row");
        assert_eq!(start_row.payload["day_before"], json!(day - 1));
        assert_eq!(start_row.payload["day_after"], json!(day));
        assert_eq!(start_row.payload["event_ids"], json!([]));
        let summary_row = rows
            .iter()
            .find(|r| r.day == day && r.rtype == "sim.summary")
            .expect("summary row");
        assert_eq!(summary_row.payload["daily_summary"], json!(narrative(day)));
    }
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"), 18);

    // Tier-1 summaries: exactly one row per day ({pass}#0), no
    // duplicates, content the simulation output verbatim.
    let summaries = list_summaries(&store, Some(1), None).expect("list summaries");
    assert_eq!(summaries.len(), 5);
    for (idx, row) in summaries.iter().enumerate() {
        let day = idx as i64 + 1;
        assert_eq!(row.summary_id, format!("sim_tick_d{day}#0"));
        assert_eq!(row.content, narrative(day));
        assert_eq!(row.day, day);
    }
}
// --- test 2: mid-window failure loses only the failed day; a rerun of
// the SAME window converges to the clean-run twin (§4, §7.2) ---------------

#[tokio::test]
async fn midwindow_failure_rerun_converges_to_clean_run() {
    // Store A: the clean-run twin — never fails; its fingerprint is
    // the convergence target.
    let twin_tmp = TempStore::new("conv-twin");
    let twin = twin_tmp.create();
    let twin_jroot = TempRoot::new("conv-twin");
    let twin_journal = journal_at(twin_jroot.path());
    init_play_state(&twin, 0).expect("init play state");
    let registry = registry();
    let twin_transport = Arc::new(FakeTransport::new((1..=5i64).map(response).collect()));
    let twin_client = client(twin_transport.clone());
    skip(&twin, &twin_client, &twin_journal, &registry, 1, 5).await;
    assert_eq!(twin_transport.requests().len(), 5);
    let expected = fingerprint(&twin);

    // Store B: the failing store — window [1, 5] with day 3's live
    // call dying (both bounded re-invoke attempts get 500s).
    let tmp = TempStore::new("conv-fail");
    let store = tmp.create();
    let jroot = TempRoot::new("conv-fail");
    let journal = journal_at(jroot.path());
    init_play_state(&store, 0).expect("init play state");
    let failing = Arc::new(FakeTransport::with_statuses(vec![
        (200, response(1)),
        (200, response(2)),
        (500, json!({})),
        (500, json!({})),
    ]));
    let failing_client = client(failing.clone());
    let err = run_skip_window(
        &store,
        &failing_client,
        &journal,
        &registry,
        1,
        5,
        CONFIG_NAME,
        &pc(),
        RULES,
        PC_STATE,
    )
    .await
    .expect_err("the failing window must fail");
    // The named exhaustion failure — exactly four requests (two good
    // days + the failed day's two bounded attempts), no loop.
    assert!(
        matches!(err, PipelineError::ReInvokeExhausted),
        "got {err:?}"
    );
    assert_eq!(failing.requests().len(), 4);

    // Only the failed day is lost (§4): refs exist for days < 3 ONLY,
    // the calendar sits at day 2, and day 3 leaves no committed
    // partial state (no rows, no sidecar, no journal observation).
    let expected_partial: BTreeSet<String> = (1..=2i64).map(ref_name).collect();
    assert_eq!(ref_names(&store), expected_partial);
    assert_eq!(get_current_day(&store).expect("current day"), Some(2));
    let pass3 = tick_pass_id(3).expect("tick pass id");
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"), 4);
    assert!(
        !all_rows(&store).iter().any(|r| r.day == 3),
        "no partial day-3 rows"
    );
    assert!(
        !sidecar(jroot.path(), &pass3).exists(),
        "no sidecar for the failed day"
    );
    assert!(journal.lookup(&pass3, 3).expect("lookup").is_none());
    let summaries = list_summaries(&store, Some(1), None).expect("list summaries");
    assert_eq!(summaries.len(), 2, "only days 1-2 promoted");
    // Rerun the SAME window with a healthy transport: the driver
    // resumes from the registry anchor (day 3) — committed days 1-2
    // are NOT re-simulated (zero transport for them), the failed day
    // replays live (its observation never journaled), days 4-5 run.
    let good = Arc::new(FakeTransport::new(vec![
        response(3),
        response(4),
        response(5),
    ]));
    let good_client = client(good.clone());
    let rerun = skip(&store, &good_client, &journal, &registry, 1, 5).await;
    assert_eq!(
        good.requests().len(),
        3,
        "only missing days reach the model"
    );
    assert_eq!(rerun.start_day, 1);
    assert_eq!(rerun.end_day, 5);
    assert!(rerun.sweep_ran);
    assert_eq!(rerun.days.len(), 3, "only the missing days re-ran");
    for (idx, day_report) in rerun.days.iter().enumerate() {
        let day = idx as i64 + 3;
        let pass_id = tick_pass_id(day).expect("tick pass id");
        assert_eq!(day_report.day, day);
        assert_eq!(day_report.pass_id, pass_id);
        assert_eq!(
            day_report.checkpoint.ref_name,
            day_checkpoint_ref(day).expect("day ref")
        );
        assert_eq!(day_report.simulated_output, narrative(day));
        assert!(
            day_report.promoted,
            "day {day} promotes on its first commit"
        );
    }

    // Convergence (§4): the post-rerun state EQUALS the clean-run
    // twin's fingerprint — refs, rows, tier-1 summaries, calendar
    // (commit hashes excluded: they differ across DB files by
    // construction).
    assert_eq!(fingerprint(&store), expected);
}
// --- test 3: rerunning a fully-committed window is a no-op success (§4) --

#[tokio::test]
async fn rerun_of_committed_window_is_idempotent() {
    let tmp = TempStore::new("idempotent");
    let store = tmp.create();
    let jroot = TempRoot::new("idempotent");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new((1..=5i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    // First run: the window [1, 5] to completion.
    let first = skip(&store, &client, &journal, &registry, 1, 5).await;
    assert_eq!(first.days.len(), 5);
    assert_eq!(get_current_day(&store).expect("current day"), Some(5));
    let rows_before = all_rows(&store);
    let committed_before = raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle");
    let refs_before = ref_names(&store);
    let summaries_before = list_summaries(&store, Some(1), None).expect("list summaries");
    let calls_before = transport.requests().len();
    assert_eq!(calls_before, 5);

    // Rerun the SAME fully-committed window: the registry probe marks
    // it complete, so the run is a no-op success — no day units.
    let rerun = skip(&store, &client, &journal, &registry, 1, 5).await;
    assert_eq!(rerun.start_day, 1);
    assert_eq!(rerun.end_day, 5);
    assert!(rerun.sweep_ran);
    assert!(
        rerun.days.is_empty(),
        "a fully committed window runs no day units"
    );

    // Zero new refs, zero duplicate rows, no double calendar advance,
    // no duplicate summaries, zero extra transport calls.
    assert_eq!(ref_names(&store), refs_before);
    assert_eq!(all_rows(&store), rows_before);
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"),
        committed_before
    );
    assert_eq!(get_current_day(&store).expect("current day"), Some(5));
    assert_eq!(
        list_summaries(&store, Some(1), None).expect("list summaries"),
        summaries_before
    );
    assert_eq!(
        transport.requests().len(),
        calls_before,
        "a committed window re-simulates nothing"
    );
}

// --- test 4: the LOD manifest rides the batch day report (§5-5) ------------

/// §5 item 5 (0010-T5): the batch's `BatchDayReport.manifest` carries
/// the day's LOD manifest on the RETURN value — while the pinned
/// day-fact rows `{pass_id}#2`/`#5` stay byte-identical (the manifest
/// never rides the chronicle: no extra rows). The planner is pure: an
/// unchanged world yields the IDENTICAL manifest every day, and the
/// binding is the resolved template's content hash.
#[tokio::test]
async fn batch_day_reports_carry_the_lod_manifest() {
    let tmp = TempStore::new("lod-batch");
    let store = tmp.create();
    let jroot = TempRoot::new("lod-batch");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new((1..=2i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    // Seed one character: the manifest's single candidate.
    let baker = EntityId::parse("char.npc.baker").expect("valid fixture id");
    create_character(
        &store,
        &baker,
        "npc",
        CharacterProvenance::Campaign,
        None,
        "Baker",
        &json!({}),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");

    let report = skip(&store, &client, &journal, &registry, 1, 2).await;
    assert_eq!(report.days.len(), 2);

    // Every day's report carries the manifest: exactly the seeded
    // character — Background tier (no deadline/clock/protected
    // pressure), simulated at the default budget, cost = the BG
    // skeleton golden (11 tokens).
    let template = resolve(&store, CONFIG_NAME, Role::Simulation).expect("resolve template");
    for day_report in &report.days {
        assert_eq!(day_report.manifest.items.len(), 1);
        let item = &day_report.manifest.items[0];
        assert_eq!(item.entity, "char.npc.baker");
        assert_eq!(item.tier, LodTier::Background);
        assert_eq!(item.disposition, Disposition::Simulated);
        assert_eq!(item.demoted_from, None);
        assert!(item.source_ids.is_empty(), "plain chars carry no sources");
        assert_eq!(item.budget_consumed, 11);
        assert_eq!(item.profile_binding, template.content_hash);
    }
    // Pure planner, unchanged world: the two days' manifests are
    // IDENTICAL (determinism at the seam).
    assert_eq!(report.days[0].manifest, report.days[1].manifest);

    // The pinned rows stay byte-identical: exactly the two pinned
    // day-fact ids per day, in order — the manifest rides the return
    // value ONLY (no extra DAY rows; the barriers committed all of
    // them: a raw reader sees exactly 12 — the 4 day rows + the 8
    // window-sweep rows under sim_sweep_d1_d2).
    let rows = all_rows(&store);
    assert_eq!(
        rows.len(),
        12,
        "2 days × 2 pinned day-fact rows + 8 sweep rows"
    );
    for day in 1..=2i64 {
        let pass_id = tick_pass_id(day).expect("tick pass id");
        assert_eq!(pass_row_ids(tmp.path(), &pass_id), expected_ids(&pass_id));
    }
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"), 12);
}

// --- test 5: 0010-T6 part B2 — the batched day-start row is byte-identical
// to the tick path's (design §5 test 3) --------------------------------------

/// One `thread.progress` chronicle record — the window-increment read
/// source (simulation_tick.rs prog_rec precedent).
fn prog_rec(
    pass_id: &str,
    step_seq: usize,
    day: i64,
    thread: &str,
    segments: i64,
) -> ChronicleRecord {
    ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day,
        scope: "town".to_string(),
        rtype: "thread.progress".to_string(),
        payload: json!({ "thread": thread, "segments": segments, "evidence": "a deed witnessed" }),
        visibility: Visibility::Player,
        provenance: Provenance::Simulated,
    }
}

/// Seed the bookkeeping world for the batch/tick identity test: one
/// live character (giver liveness), one seed chronicle record (the
/// `chronicle` objective condition's liveness source), three OPEN
/// threads (an obligation due ON the simulated day with a full clock,
/// a quest due later with a full clock, and an overdue quest whose
/// `Pred` condition blocks auto-completion), and day-1 progress
/// increments that fill the two full clocks — the simulation_tick.rs
/// seam-test world, verbatim, so both stores hold an IDENTICAL pre-run
/// state.
fn seed_bookkeeping_world(store: &Store) {
    // One live character (giver liveness fixture — threads.rs seed_char
    // precedent).
    let baker = EntityId::parse("char.npc.baker").expect("valid fixture id");
    create_character(
        store,
        &baker,
        "npc",
        CharacterProvenance::Campaign,
        None,
        "Baker",
        &json!({}),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");

    // The seed chronicle record: a `chronicle` objective condition's
    // `(pass_id, step_seq)` PK must EXIST at thread-creation time (the
    // log is the liveness source).
    chronicle::append(
        store,
        &ChronicleRecord {
            pass_id: "seedpass".to_string(),
            step_seq: 1,
            day: 0,
            scope: "town".to_string(),
            rtype: "scene.note".to_string(),
            payload: json!({ "text": "the guild posts the favor" }),
            visibility: Visibility::Player,
            provenance: Provenance::Authored,
        },
    )
    .expect("seed chronicle record");

    // Three OPEN threads (the B1 seam-test world, verbatim — report
    // order is by thread id): favor-due (deadline day 1 = day_after ⇒
    // OnTrack, DUE in the window, clock 1/1 filled ⇒ completion +
    // fulfillment proposal), complete-me (deadline day 5 ⇒ not due,
    // clock 2/2 filled ⇒ completion), overdue-failed (deadline day 0 ⇒
    // strictly past ⇒ Overdue, clock 0/1 ⇒ failure proposal; a `Pred`
    // condition blocks auto-completion with a named note).
    let chron_cond = || ObjectiveCondition::Chronicle {
        pass_id: "seedpass".to_string(),
        step_seq: 1,
    };
    let pred_cond =
        ObjectiveCondition::Pred(EntityId::parse("pred.state.anything").expect("valid id"));
    let scheduled = |n: i64| ThreadDeadline::Scheduled {
        day: Date::try_from_day_number(n).expect("valid day number"),
        window_start: None,
        window_end: None,
    };
    create_thread(
        store,
        &EntityId::parse("thread.obligation.favor-due").expect("valid fixture id"),
        &ThreadStatus::Open,
        &[chron_cond()],
        &baker,
        &[],
        1,
        Some(scheduled(1)),
        Visibility::Player,
    )
    .expect("create favor-due thread");
    create_thread(
        store,
        &EntityId::parse("thread.quest.complete-me").expect("valid fixture id"),
        &ThreadStatus::Open,
        &[chron_cond()],
        &baker,
        &[],
        2,
        Some(scheduled(5)),
        Visibility::Player,
    )
    .expect("create complete-me thread");
    create_thread(
        store,
        &EntityId::parse("thread.quest.overdue-failed").expect("valid fixture id"),
        &ThreadStatus::Open,
        &[pred_cond],
        &baker,
        &[],
        1,
        Some(scheduled(0)),
        Visibility::Player,
    )
    .expect("create overdue-failed thread");

    // Day-1 progress increments (inside the simulated day's window):
    // favor-due fills 1/1, complete-me fills 2/2, overdue-failed stays 0.
    append_thread_progress(
        store,
        &prog_rec("progpass", 1, 1, "thread.obligation.favor-due", 1),
    )
    .expect("seed progress");
    append_thread_progress(
        store,
        &prog_rec("progpass", 2, 1, "thread.quest.complete-me", 1),
    )
    .expect("seed progress");
    append_thread_progress(
        store,
        &prog_rec("progpass", 3, 1, "thread.quest.complete-me", 1),
    )
    .expect("seed progress");
}

/// 0010-T6 design §5 test 3 (part B2): the SAME day run via the batch
/// day-unit produces a byte-identical collect row (payload incl.
/// `bookkeeping`) to the tick path. Two identical seeded worlds: store
/// A runs day 1 through `run_day_tick`, store B through
/// `run_skip_window` over the one-day window [1, 1]. The `sim.day_start`
/// rows — same id `{pass}#2`, same identity — compare EQUAL
/// field-for-field, and the payload's `bookkeeping` key carries both
/// reports over the seeded world (non-vacuous: the fold is pinned
/// against B1's behavior, which the B1 seam test pins concretely).
#[tokio::test]
async fn batched_day_start_row_is_byte_identical_to_the_tick_path() {
    // Store A: the TICK path runs day 1.
    let tick_tmp = TempStore::new("identity-tick");
    let tick_store = tick_tmp.create();
    let tick_jroot = TempRoot::new("identity-tick");
    let tick_journal = journal_at(tick_jroot.path());
    let tick_client = client(Arc::new(FakeTransport::new(vec![response(1)])));
    let tick_registry = registry();
    init_play_state(&tick_store, 0).expect("init play state");
    seed_bookkeeping_world(&tick_store);

    let pass_id = tick_pass_id(1).expect("tick pass id");
    run_day_tick(
        &tick_store,
        &tick_client,
        &tick_journal,
        &tick_registry,
        &pass_id,
        CONFIG_NAME,
        &pc(),
        RULES,
        PC_STATE,
    )
    .await
    .expect("run_day_tick");

    // Store B: the BATCH path runs the SAME day ([1, 1] window).
    let batch_tmp = TempStore::new("identity-batch");
    let batch_store = batch_tmp.create();
    let batch_jroot = TempRoot::new("identity-batch");
    let batch_journal = journal_at(batch_jroot.path());
    let batch_client = client(Arc::new(FakeTransport::new(vec![response(1)])));
    let batch_registry = registry();
    init_play_state(&batch_store, 0).expect("init play state");
    seed_bookkeeping_world(&batch_store);

    let report = skip(
        &batch_store,
        &batch_client,
        &batch_journal,
        &batch_registry,
        1,
        1,
    )
    .await;
    assert_eq!(report.days.len(), 1);
    assert_eq!(
        report.days[0].pass_id, pass_id,
        "the batch day owns the same pass id"
    );

    // The collect rows: byte-identical (field-for-field, payload
    // included) across the two paths.
    let tick_row = all_rows(&tick_store)
        .into_iter()
        .find(|r| r.rtype == "sim.day_start")
        .expect("tick day_start row");
    let batch_row = all_rows(&batch_store)
        .into_iter()
        .find(|r| r.rtype == "sim.day_start")
        .expect("batch day_start row");
    assert_eq!(
        tick_row, batch_row,
        "the batched day-start row must equal the tick path's"
    );

    // Row identity unchanged (design §3.5): step 2, day = day_after,
    // Authored, Gm, scope simulation — the B2 fold adds payload, never
    // identity.
    assert_eq!(batch_row.pass_id, pass_id);
    assert_eq!(batch_row.step_seq, 2);
    assert_eq!(batch_row.day, 1);
    assert_eq!(batch_row.scope, "simulation");
    assert_eq!(batch_row.provenance, Provenance::Authored);
    assert_eq!(batch_row.visibility, Visibility::Gm);

    // Non-vacuity: the `bookkeeping` key folds BOTH reports over the
    // seeded world (the tick's own concrete shape is pinned by the B1
    // seam test — here the cross-path equality is the pin).
    let bookkeeping = &batch_row.payload["bookkeeping"];
    assert!(
        bookkeeping.is_object(),
        "the day-start payload folds the bookkeeping reports"
    );
    let items = bookkeeping["deadlines_clocks"]["items"]
        .as_array()
        .expect("deadlines_clocks.items");
    assert!(
        !items.is_empty(),
        "the seeded world produces deadline items"
    );
    assert!(
        bookkeeping["obligations"].is_object(),
        "the obligations report rides the payload"
    );
}

// --- tests 6-9: 0010-T6 window-sweep bookkeeping pins (the sweep's
// committed-row contract: window-scoped pass id, per-window bounds,
// failure isolation, re-run idempotence) -----------------------------------

/// Sweep rows commit under the WINDOW-SCOPED pass id with the pinned
/// literals: `sim_sweep_d1_d2` carrying `#1` (deadlines/clocks) and
/// `#2` (obligations) — Gm, Authored, scope simulation, day = window
/// end, payload = window bounds + the report. Non-vacuity: the seeded
/// bookkeeping world produces NON-EMPTY `items` in BOTH reports. No
/// sweep-id leaks into per-day rows (literal `sim_tick_d<day>` pins),
/// and refs remain exactly the per-day checkpoint refs (the sweep
/// writes NO ref).
#[tokio::test]
async fn sweep_rows_present_under_window_scoped_pass_id() {
    let tmp = TempStore::new("sweep-pass");
    let store = tmp.create();
    let jroot = TempRoot::new("sweep-pass");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new((1..=2i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_bookkeeping_world(&store);

    let report = skip(&store, &client, &journal, &registry, 1, 2).await;
    assert_eq!(report.start_day, 1);
    assert_eq!(report.end_day, 2);
    assert!(report.sweep_ran);
    assert_eq!(
        transport.requests().len(),
        2,
        "one call per day, sweep is pure"
    );

    // The window-scoped pass id: exactly eight rows, in step order,
    // under the literal pass id (never recomputed from production).
    assert_eq!(
        pass_row_ids(tmp.path(), "sim_sweep_d1_d2"),
        vec![
            "sim_sweep_d1_d2#1".to_string(),
            "sim_sweep_d1_d2#2".to_string(),
            "sim_sweep_d1_d2#3".to_string(),
            "sim_sweep_d1_d2#4".to_string(),
            "sim_sweep_d1_d2#5".to_string(),
            "sim_sweep_d1_d2#6".to_string(),
            "sim_sweep_d1_d2#7".to_string(),
            "sim_sweep_d1_d2#8".to_string()
        ]
    );

    let rows = all_rows(&store);
    let sweep_rows: Vec<&ChronicleRecord> = rows
        .iter()
        .filter(|r| r.pass_id == "sim_sweep_d1_d2")
        .collect();
    assert_eq!(sweep_rows.len(), 8, "exactly the eight sweep rows");

    // Row 1 — deadlines/clocks: step 1, day = window end, Gm /
    // Authored / simulation, payload = window bounds + the report.
    let dl = rows
        .iter()
        .find(|r| r.pass_id == "sim_sweep_d1_d2" && r.rtype == "sim.bookkeeping_deadlines_clocks")
        .expect("sweep deadlines row");
    assert_eq!(dl.step_seq, 1);
    assert_eq!(dl.day, 2);
    assert_eq!(dl.scope, "simulation");
    assert_eq!(dl.visibility, Visibility::Gm);
    assert_eq!(dl.provenance, Provenance::Authored);
    assert_eq!(dl.payload["day_before"], json!(1));
    assert_eq!(dl.payload["day_after"], json!(2));
    // Non-vacuity: the seeded world yields deadline/clock items.
    let dl_items = dl.payload["deadlines_clocks"]["items"]
        .as_array()
        .expect("deadlines_clocks.items");
    assert!(
        !dl_items.is_empty(),
        "the seeded world produces deadline items"
    );

    // Row 2 — obligations: step 2, the same identity contract.
    let ob = rows
        .iter()
        .find(|r| r.pass_id == "sim_sweep_d1_d2" && r.rtype == "sim.bookkeeping_obligations")
        .expect("sweep obligations row");
    assert_eq!(ob.step_seq, 2);
    assert_eq!(ob.day, 2);
    assert_eq!(ob.scope, "simulation");
    assert_eq!(ob.visibility, Visibility::Gm);
    assert_eq!(ob.provenance, Provenance::Authored);
    assert_eq!(ob.payload["day_before"], json!(1));
    assert_eq!(ob.payload["day_after"], json!(2));
    let ob_items = ob.payload["obligations"]["items"]
        .as_array()
        .expect("obligations.items");
    assert!(
        !ob_items.is_empty(),
        "the seeded world produces obligation items"
    );

    // Row 3 — propagation (T7 step 3): the same identity contract
    // EXCEPT provenance (T7 rows are Simulated — the model-free
    // planner's output is simulation-derived, design :333-336). The
    // payload carries the window bounds + the pinned report: this
    // fixture's window [1, 2] holds the 3 progpass day-1 records +
    // the 4 committed tick rows (7 sources) and NO edges ⇒ empty
    // appends/evidence, zero hearers.
    let pg = rows
        .iter()
        .find(|r| r.pass_id == "sim_sweep_d1_d2" && r.rtype == "sim.bookkeeping_propagation")
        .expect("sweep propagation row");
    assert_eq!(pg.step_seq, 3);
    assert_eq!(pg.day, 2);
    assert_eq!(pg.scope, "simulation");
    assert_eq!(pg.visibility, Visibility::Gm);
    assert_eq!(pg.provenance, Provenance::Simulated);
    assert_eq!(
        pg.payload,
        json!({
            "day_before": 1,
            "day_after": 2,
            "window": [1, 2],
            "propagation": {
                "appends": [],
                "evidence": [],
                "hearer_count": 0,
                "source_count": 7,
            },
        }),
        "the T7 propagation row is the pinned deterministic report"
    );

    // Row 4 — drift (T7 step 4): the same identity contract; no
    // edges ⇒ the pinned empty report.
    let dr = rows
        .iter()
        .find(|r| r.pass_id == "sim_sweep_d1_d2" && r.rtype == "sim.bookkeeping_drift")
        .expect("sweep drift row");
    assert_eq!(dr.step_seq, 4);
    assert_eq!(dr.day, 2);
    assert_eq!(dr.scope, "simulation");
    assert_eq!(dr.visibility, Visibility::Gm);
    assert_eq!(dr.provenance, Provenance::Simulated);
    assert_eq!(
        dr.payload,
        json!({
            "day_before": 1,
            "day_after": 2,
            "window": [1, 2],
            "drift": {
                "proposals": [],
                "appends": [],
                "drifted": 0,
                "proposed": 0,
                "skipped": 0,
            },
        }),
        "the T7 drift row is the pinned deterministic report"
    );

    // No sweep-id leakage: the per-day rows keep their OWN pass ids
    // (literal pins), and the ONLY rows carrying a `sim_sweep`
    // prefix are the eight sweep rows (steps 1-8, T9b's completeness
    // set).
    for day in 1..=2i64 {
        assert_eq!(
            pass_row_ids(tmp.path(), &format!("sim_tick_d{day}")),
            vec![format!("sim_tick_d{day}#2"), format!("sim_tick_d{day}#5")]
        );
    }
    assert_eq!(
        rows.iter()
            .filter(|r| r.pass_id.starts_with("sim_sweep"))
            .count(),
        8,
        "no sweep-id leakage into per-day rows"
    );

    // Row inventory: 2 days × 2 day-fact rows + the 8 sweep rows +
    // the 4 seeded rows (1 seed chronicle record + 3 progress
    // increments) — nothing else.
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"), 16);

    // Refs: exactly the per-day checkpoint refs for days 1-2 — the
    // sweep writes NO ref (the per-day refs remain the only anchors).
    let expected: BTreeSet<String> = (1..=2i64).map(ref_name).collect();
    assert_eq!(expected.len(), 2);
    assert_eq!(ref_names(&store), expected);
}

/// The window-scoped pass id carries the window BOUNDS: two adjacent
/// windows on ONE store produce FOUR distinct sweep rows —
/// `sim_sweep_d1_d2#1/#2` AND `sim_sweep_d3_d5#1/#2` — with the
/// correct rtypes and each window's OWN bounds (day_after 2 and 5).
/// No collision, no overwrite (literal pass-id pins).
#[tokio::test]
async fn sweep_pass_ids_do_not_collide_across_windows() {
    let tmp = TempStore::new("sweep-collide");
    let store = tmp.create();
    let jroot = TempRoot::new("sweep-collide");
    let journal = journal_at(jroot.path());
    // ONE transport for BOTH windows: responses are consumed in
    // order (days 1-2, then days 3-5 — the calendar continues).
    let transport = Arc::new(FakeTransport::new((1..=5i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_bookkeeping_world(&store);

    skip(&store, &client, &journal, &registry, 1, 2).await;
    skip(&store, &client, &journal, &registry, 3, 5).await;
    assert_eq!(
        transport.requests().len(),
        5,
        "one call per day across both windows"
    );

    // BOTH windows' sweep rows are present — literal pass ids, eight
    // rows each (bookkeeping steps 1/2 + T7 steps 3/4 + T8 steps
    // 5/6/7 + T9 step 8), in step order.
    assert_eq!(
        pass_row_ids(tmp.path(), "sim_sweep_d1_d2"),
        vec![
            "sim_sweep_d1_d2#1".to_string(),
            "sim_sweep_d1_d2#2".to_string(),
            "sim_sweep_d1_d2#3".to_string(),
            "sim_sweep_d1_d2#4".to_string(),
            "sim_sweep_d1_d2#5".to_string(),
            "sim_sweep_d1_d2#6".to_string(),
            "sim_sweep_d1_d2#7".to_string(),
            "sim_sweep_d1_d2#8".to_string()
        ]
    );
    assert_eq!(
        pass_row_ids(tmp.path(), "sim_sweep_d3_d5"),
        vec![
            "sim_sweep_d3_d5#1".to_string(),
            "sim_sweep_d3_d5#2".to_string(),
            "sim_sweep_d3_d5#3".to_string(),
            "sim_sweep_d3_d5#4".to_string(),
            "sim_sweep_d3_d5#5".to_string(),
            "sim_sweep_d3_d5#6".to_string(),
            "sim_sweep_d3_d5#7".to_string(),
            "sim_sweep_d3_d5#8".to_string()
        ]
    );

    let rows = all_rows(&store);
    // Exactly SIXTEEN sweep rows in total — the second window did not
    // overwrite the first.
    let sweep_rows: Vec<&ChronicleRecord> = rows
        .iter()
        .filter(|r| r.pass_id.starts_with("sim_sweep"))
        .collect();
    assert_eq!(sweep_rows.len(), 16, "two windows × eight sweep rows");

    // Per-window identity: the eight rows at steps 1/2/3/4/5/6/7/8,
    // steps 1/2 Gm / Authored / simulation and steps 3-7 Gm /
    // Simulated / simulation, and the window's OWN bounds (day =
    // day_after; the payload carries both bounds).
    for (pass_id, start, end) in [("sim_sweep_d1_d2", 1i64, 2i64), ("sim_sweep_d3_d5", 3, 5)] {
        let window: Vec<&ChronicleRecord> = rows.iter().filter(|r| r.pass_id == pass_id).collect();
        assert_eq!(window.len(), 8, "window {pass_id}");
        let dl = window
            .iter()
            .find(|r| r.rtype == "sim.bookkeeping_deadlines_clocks")
            .expect("sweep deadlines row");
        let ob = window
            .iter()
            .find(|r| r.rtype == "sim.bookkeeping_obligations")
            .expect("sweep obligations row");
        let pg = window
            .iter()
            .find(|r| r.rtype == "sim.bookkeeping_propagation")
            .expect("sweep propagation row");
        let dr = window
            .iter()
            .find(|r| r.rtype == "sim.bookkeeping_drift")
            .expect("sweep drift row");
        assert_eq!(dl.step_seq, 1);
        assert_eq!(ob.step_seq, 2);
        assert_eq!(pg.step_seq, 3);
        assert_eq!(dr.step_seq, 4);
        for row in [dl, ob] {
            assert_eq!(row.day, end, "window {pass_id} row day");
            assert_eq!(row.scope, "simulation");
            assert_eq!(row.visibility, Visibility::Gm);
            assert_eq!(row.provenance, Provenance::Authored);
            assert_eq!(row.payload["day_before"], json!(start));
            assert_eq!(row.payload["day_after"], json!(end));
        }
        for row in [pg, dr] {
            assert_eq!(row.day, end, "window {pass_id} T7 row day");
            assert_eq!(row.scope, "simulation");
            assert_eq!(row.visibility, Visibility::Gm);
            // T7 divergence from the T6 pair (design :333-336): the
            // model-free planner rows are SIMULATED, not Authored.
            assert_eq!(row.provenance, Provenance::Simulated);
            assert_eq!(row.payload["day_before"], json!(start));
            assert_eq!(row.payload["day_after"], json!(end));
            assert_eq!(
                row.payload["window"],
                json!([start, end]),
                "window {pass_id} T7 row carries its OWN window"
            );
        }
    }

    // Refs: the five per-day refs, days 1-5 — still no sweep ref.
    let expected: BTreeSet<String> = (1..=5i64).map(ref_name).collect();
    assert_eq!(ref_names(&store), expected);
}

/// A window that FAILS mid-day commits NO sweep rows: the sweep runs
/// only after every day unit commits, so a window whose day 2 dies
/// (both bounded re-invoke attempts get 500s — the midwindow test's
/// injection, verbatim shape) leaves the failed window's sweep pass id
/// (`sim_sweep_d1_d3`) EMPTY — no `sim_sweep` row commits at all.
/// NOTE: this pins the DAY-failure variant (the only transport-owned
/// injection surface); the sweep stage itself is PURE (no transport),
/// so a true sweep-stage failure has no seam here — the sweep's
/// commit/guard contract is pinned by the rerun-idempotence test
/// below instead. No src/ seam was invented for this.
#[tokio::test]
async fn failed_window_commits_no_sweep_rows() {
    let tmp = TempStore::new("sweep-fail");
    let store = tmp.create();
    let jroot = TempRoot::new("sweep-fail");
    let journal = journal_at(jroot.path());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    // Window [1, 3] with day 2's live call dying: the first attempt
    // AND both bounded re-invoke attempts get 500s (the midwindow
    // test's failing-transport setup, verbatim shape).
    let failing = Arc::new(FakeTransport::with_statuses(vec![
        (200, response(1)),
        (500, json!({})),
        (500, json!({})),
    ]));
    let failing_client = client(failing.clone());
    let err = run_skip_window(
        &store,
        &failing_client,
        &journal,
        &registry,
        1,
        3,
        CONFIG_NAME,
        &pc(),
        RULES,
        PC_STATE,
    )
    .await
    .expect_err("the failing window must fail");
    // The named exhaustion failure — exactly three requests (one good
    // day + the failed day's two bounded attempts), no loop.
    assert!(
        matches!(err, PipelineError::ReInvokeExhausted),
        "got {err:?}"
    );
    assert_eq!(failing.requests().len(), 3);

    // The failed window's sweep committed NOTHING: the window-scoped
    // pass id holds no rows, and no row anywhere carries a
    // `sim_sweep` prefix (the sweep never ran — days must ALL commit
    // before it).
    assert!(
        pass_row_ids(tmp.path(), "sim_sweep_d1_d3").is_empty(),
        "the failed window's sweep committed no rows"
    );
    let rows = all_rows(&store);
    assert_eq!(
        rows.iter()
            .filter(|r| r.pass_id.starts_with("sim_sweep"))
            .count(),
        0,
        "no sweep rows at all after a failed window"
    );

    // Only the completed day 1 committed (its two pinned day-fact
    // rows); the failed window leaves no partial state beyond it.
    assert_eq!(
        pass_row_ids(tmp.path(), "sim_tick_d1"),
        vec!["sim_tick_d1#2".to_string(), "sim_tick_d1#5".to_string()]
    );
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"), 2);
    let expected: BTreeSet<String> = [ref_name(1)].into_iter().collect();
    assert_eq!(ref_names(&store), expected);
    assert_eq!(get_current_day(&store).expect("current day"), Some(1));
}

/// Rerunning the SAME window is idempotent at the sweep: the resume
/// anchor sees days 1-2 committed and the sweep's re-run guard sees
/// all EIGHT sweep rows committed ⇒ the run is a no-op success — the raw
/// committed row count is UNCHANGED, the eight sweep rows are
/// BYTE-IDENTICAL (ids + payloads compared via serde_json::Value
/// equality), and exactly the two per-day refs remain (no sweep ref,
/// no duplicates).
#[tokio::test]
async fn sweep_rerun_is_idempotent() {
    let tmp = TempStore::new("sweep-idem");
    let store = tmp.create();
    let jroot = TempRoot::new("sweep-idem");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new((1..=2i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_bookkeeping_world(&store);

    // First run: the window [1, 2] to completion.
    let first = skip(&store, &client, &journal, &registry, 1, 2).await;
    assert_eq!(first.days.len(), 2);
    assert!(first.sweep_ran);
    assert_eq!(get_current_day(&store).expect("current day"), Some(2));

    // Capture the committed state: row count, all rows, refs, and the
    // eight sweep rows' full payloads (id + payload, step order).
    let committed_before = raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle");
    let rows_before = all_rows(&store);
    let refs_before = ref_names(&store);
    // Identity captured as the derived row key ({pass_id}#{step_seq}
    // — the canonical record id, OQ-1) + the full payload.
    let mut sweep_before: Vec<(String, Value)> = rows_before
        .iter()
        .filter(|r| r.pass_id == "sim_sweep_d1_d2")
        .map(|r| (format!("{}#{}", r.pass_id, r.step_seq), r.payload.clone()))
        .collect();
    sweep_before.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(sweep_before.len(), 8);
    assert_eq!(
        pass_row_ids(tmp.path(), "sim_sweep_d1_d2"),
        vec![
            "sim_sweep_d1_d2#1".to_string(),
            "sim_sweep_d1_d2#2".to_string(),
            "sim_sweep_d1_d2#3".to_string(),
            "sim_sweep_d1_d2#4".to_string(),
            "sim_sweep_d1_d2#5".to_string(),
            "sim_sweep_d1_d2#6".to_string(),
            "sim_sweep_d1_d2#7".to_string(),
            "sim_sweep_d1_d2#8".to_string()
        ]
    );
    let calls_before = transport.requests().len();
    assert_eq!(calls_before, 2);

    // Rerun the SAME fully-committed window with the same surfaces:
    // the registry probe marks the days complete (zero day units) and
    // the sweep guard sees its rows committed ⇒ no-op success.
    let rerun = skip(&store, &client, &journal, &registry, 1, 2).await;
    assert_eq!(rerun.start_day, 1);
    assert_eq!(rerun.end_day, 2);
    assert!(rerun.sweep_ran);
    assert!(
        rerun.days.is_empty(),
        "a fully committed window runs no day units"
    );

    // Nothing moved: same raw committed count, same rows, same refs,
    // the eight sweep rows BYTE-IDENTICAL (ids + payloads), and zero
    // extra transport calls.
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"),
        committed_before
    );
    assert_eq!(all_rows(&store), rows_before);
    let mut sweep_after: Vec<(String, Value)> = all_rows(&store)
        .iter()
        .filter(|r| r.pass_id == "sim_sweep_d1_d2")
        .map(|r| (format!("{}#{}", r.pass_id, r.step_seq), r.payload.clone()))
        .collect();
    sweep_after.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        sweep_after, sweep_before,
        "the sweep rows are byte-identical"
    );
    assert_eq!(
        pass_row_ids(tmp.path(), "sim_sweep_d1_d2"),
        vec![
            "sim_sweep_d1_d2#1".to_string(),
            "sim_sweep_d1_d2#2".to_string(),
            "sim_sweep_d1_d2#3".to_string(),
            "sim_sweep_d1_d2#4".to_string(),
            "sim_sweep_d1_d2#5".to_string(),
            "sim_sweep_d1_d2#6".to_string(),
            "sim_sweep_d1_d2#7".to_string(),
            "sim_sweep_d1_d2#8".to_string()
        ]
    );
    // Still exactly the two per-day refs — the guard committed no
    // duplicate rows and the sweep never wrote a ref.
    let expected: BTreeSet<String> = (1..=2i64).map(ref_name).collect();
    assert_eq!(expected.len(), 2);
    assert_eq!(ref_names(&store), refs_before);
    assert_eq!(ref_names(&store), expected);
    assert_eq!(
        transport.requests().len(),
        calls_before,
        "a committed window re-simulates nothing"
    );
}

// --- tests 10-11: 0010-T6 protected invariants (design OQ-2: the
// bookkeeping planner is PURE and EVENT-ONLY — it never writes
// `threads.status` or any other table) -----------------------------------------

/// Raw dump of one table through a raw engine connection (committed
/// state only — the `raw_count` precedent): every row serialized as
/// `columns|values` (Debug-rendered), sorted for determinism. The
/// no-mutation pin surface: byte-comparable across a run.
fn raw_table_dump(path: &Path, table: &str) -> String {
    use doltlite::Connection;
    let conn = Connection::open(path).expect("raw open");
    let rows = conn
        .query(&format!("SELECT * FROM {table}"), &[])
        .expect("raw dump");
    let mut lines: Vec<String> = rows
        .iter()
        .map(|row| {
            let columns = row.columns().join(",");
            let values: Vec<String> = row.values().iter().map(|v| format!("{v:?}")).collect();
            format!("{columns}|{values:?}")
        })
        .collect();
    lines.sort();
    lines.join("\n")
}

/// Seed one row in EVERY protected-adjacent domain (items, beliefs,
/// rep, edges) so the no-mutation pin below is NON-VACUOUS: each
/// domain table holds a real row before the run. Requires the baker
/// character (giver liveness fixture) to exist.
fn seed_domain_rows(store: &Store, baker: &EntityId) {
    create_catalog_item(
        store,
        &EntityId::parse("item.catalog.ration").expect("valid fixture id"),
        ItemProvenance::Campaign,
        "Ration",
        "A travel ration.",
        "food",
        None,
        &json!({}),
    )
    .expect("seed catalog item");
    create_owned_item(
        store,
        &EntityId::parse("item.owned.ration-1").expect("valid fixture id"),
        &EntityId::parse("item.catalog.ration").expect("valid fixture id"),
        1,
        baker,
        None,
    )
    .expect("seed owned item");
    create_belief(
        store,
        &EntityId::parse("belief.char.knows-baker").expect("valid fixture id"),
        &BeliefSubject::Char(baker.clone()),
        baker,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("seed belief");
    // The rep faction must be a LIVE `org` (reputation/dal.rs gate_faction
    // refuses a non-org / non-live faction), so seed one first.
    create_org(
        store,
        &EntityId::parse("org.faction.gild").expect("valid fixture id"),
        "faction",
        OrgProvenance::Campaign,
        None,
        "The Gild",
        "Fixture org.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs::default(),
        "stable",
    )
    .expect("seed org");
    create_rep(
        store,
        &EntityId::parse("rep.baker.gild").expect("valid fixture id"),
        baker,
        &EntityId::parse("org.faction.gild").expect("valid fixture id"),
        Visibility::Player,
    )
    .expect("seed rep");
    create_edge(
        store,
        &EntityId::parse("rel.edge.baker-knows-baker").expect("valid fixture id"),
        "knows",
        baker,
        baker,
        true,
        "acquaintance",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("seed edge");
}

/// 0010-T6 design §5 protected invariants: the bookkeeping planner is
/// PURE and EVENT-ONLY (design OQ-2) — a skip window whose day-unit
/// collect fold AND window sweep both run the bookkeeping stages
/// mutates NO table besides the chronicle/memory/calendar surfaces:
/// the `threads` table dump (the status-write prohibition, the exact
/// surface the planner could touch) and every seeded domain table
/// (items/beliefs/rep/edges + their secondary evidence tables) are
/// BYTE-IDENTICAL pre/post. Non-vacuity: every pinned domain table
/// holds a seeded row before the run, and the calendar advances to the
/// window end (the run happened).
#[tokio::test]
async fn bookkeeping_mutates_no_state() {
    let tmp = TempStore::new("no-mutation");
    let store = tmp.create();
    let jroot = TempRoot::new("no-mutation");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new((1..=2i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_bookkeeping_world(&store);
    let baker = EntityId::parse("char.npc.baker").expect("valid fixture id");
    seed_domain_rows(&store, &baker);

    // The tables the planner must NOT touch (design OQ-2). `threads`
    // is the primary pin (the status-write prohibition); the domain
    // tables pin the event-only boundary over seeded rows.
    let tables = [
        "threads",
        "item_catalog",
        "item_owned",
        "beliefs",
        "belief_evidence",
        "rep",
        "edges",
        "edge_evolution",
    ];
    let before: Vec<(String, String)> = tables
        .iter()
        .map(|table| ((*table).to_string(), raw_table_dump(tmp.path(), table)))
        .collect();
    // Non-vacuity of the SEEDS: every primary domain table holds a
    // real row (the secondary evidence tables are empty by
    // construction — fresh beliefs/edges carry no evidence rows).
    for (table, dump) in &before {
        if table == "belief_evidence" || table == "edge_evolution" {
            continue;
        }
        assert!(!dump.is_empty(), "{table} must hold a seeded row");
    }

    let report = skip(&store, &client, &journal, &registry, 1, 2).await;
    assert!(report.sweep_ran, "the window sweep ran");
    assert_eq!(report.days.len(), 2, "both day units ran");

    // NO mutation: every pinned table dump is byte-identical.
    for (table, pre) in &before {
        assert_eq!(
            raw_table_dump(tmp.path(), table),
            *pre,
            "table {table} must be byte-identical (bookkeeping is event-only, OQ-2)"
        );
    }
    // Non-vacuity of the RUN: the calendar advanced to the window end.
    assert_eq!(get_current_day(&store).expect("current day"), Some(2));
}

// --- T9b §5 item 9: the sweep's step-8 row IS the T9 schedule flag ------

/// 0010-T9b §5 item 9 (sweep seam): a CLEAN sweep run (the seeded world
/// flags nothing player-facing — no agreed events, no PC arcs ⇒ no
/// RequestApproval ⇒ the barrier commits) durably materializes the
/// window-scoped pass with exactly eight rows: steps 1-7 (T6-T8) plus
/// the T9 step-8 row — rtype `sim.flag`, step_seq 8 (LAST — no row
/// exceeds it), day = the window end, provenance Authored, and the
/// payload is the `ScheduleAdjustmentReport` VERBATIM (batch.rs
/// :806-853): the window-granular mirror (§1g) pins `window` = the
/// sweep window and `day` = the window end; the inert world (no
/// events) yields empty flags/proposals.
#[tokio::test]
async fn sweep_step_eight_row_is_the_t9_schedule_flag() {
    let tmp = TempStore::new("sweep-step8");
    let store = tmp.create();
    let jroot = TempRoot::new("sweep-step8");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new((1..=2i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_bookkeeping_world(&store);

    // Clean run: nothing player-facing is pending ⇒ the sweep commits
    // durably — the RAW read witnesses the committed set (the paused
    // counterpart pins the working-set semantics in the t7_seam suite).
    let report = skip(&store, &client, &journal, &registry, 1, 2).await;
    assert!(report.sweep_ran, "the window sweep ran");
    assert_eq!(report.days.len(), 2, "both day units ran");
    assert_eq!(get_current_day(&store).expect("current day"), Some(2));

    let pass = "sim_sweep_d1_d2";
    assert_eq!(
        pass_row_ids(tmp.path(), pass),
        (1..=8i64)
            .map(|i| format!("{pass}#{i}"))
            .collect::<Vec<_>>(),
        "the clean sweep durably commits all eight rows"
    );

    let rows = all_rows(&store);
    let step8 = rows
        .iter()
        .find(|r| r.pass_id == pass && r.step_seq == 8)
        .expect("the T9 step-8 row");
    assert_eq!(
        step8.rtype, "sim.flag",
        "the T9 seam reuses the tick's rtype"
    );
    assert_eq!(step8.day, 2, "the row's day is the window end");
    assert_eq!(step8.provenance, Provenance::Authored);
    // The payload is the report VERBATIM (A4 — the SAME serde shape as
    // the tick's reconcile row): `window` = [start, end] and `day` =
    // the window end over the inert world.
    assert_eq!(step8.payload["window"], json!([1, 2]));
    assert_eq!(step8.payload["day"], json!(2));
    assert_eq!(step8.payload["flags"], json!([]));
    assert_eq!(step8.payload["proposals"], json!([]));
    assert!(step8.payload["routed"].is_array(), "routed stays an array");
    // The step-8 row is the pass's LAST row.
    let later: Vec<usize> = rows
        .iter()
        .filter(|r| r.pass_id == pass && r.step_seq > 8)
        .map(|r| r.step_seq)
        .collect();
    assert!(later.is_empty(), "the step-8 row is the pass's last row");
}

// --- T9b §5 item 11: the sweep pass writes ZERO domain rows -------------

/// 0010-T9b §5 item 11 (the B1 analogue, sweep side): a flag-only run —
/// the T9 stage flags but nothing applies — writes ZERO domain rows.
/// The `bookkeeping_mutates_no_state` precedent (T6 OQ-2) extended with
/// the EVENTS table (the event-disposition surface the T9 report
/// touches): every domain-table dump is byte-identical pre/post —
/// including a seeded INERT event (non-vacuity: the events dump holds
/// a real row; the inert event flags nothing and stays untouched).
/// Only apply writes event rows; the pass stages ride everything on
/// the step-8 row's payload (§1c).
#[tokio::test]
async fn t9_sweep_writes_no_domain_rows() {
    let tmp = TempStore::new("sweep-no-domain");
    let store = tmp.create();
    let jroot = TempRoot::new("sweep-no-domain");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new((1..=2i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_bookkeeping_world(&store);
    let baker = EntityId::parse("char.npc.baker").expect("valid fixture id");
    seed_domain_rows(&store, &baker);

    // An INERT event (the non-vacuity anchor for the events pin): not
    // player-agreed, no window, no thread link ⇒ the sweep flags
    // nothing about it and never touches it.
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
    let inert_event = EventRecord {
        event_id: EntityId::parse("event.main.inert").expect("valid fixture id"),
        scope_anchor: EntityId::parse("scope.region.theland").expect("valid fixture id"),
        scheduled_date: Date::try_from_day_number(0).expect("valid day number"),
        window_start: None,
        window_end: None,
        player_agreed: false,
        undecided: false,
        world_event: false,
        visibility: Visibility::Player,
        prereqs: vec![],
        resource_reqs: vec![],
    };
    create_event(&store, &inert_event).expect("seed inert event");

    // The tables the pass must NOT touch (OQ-2 + the events surface).
    let tables = [
        "threads",
        "item_catalog",
        "item_owned",
        "beliefs",
        "belief_evidence",
        "rep",
        "edges",
        "edge_evolution",
        "events",
    ];
    let before: Vec<(String, String)> = tables
        .iter()
        .map(|table| ((*table).to_string(), raw_table_dump(tmp.path(), table)))
        .collect();
    // Non-vacuity of the SEED: the events dump holds the inert row (the
    // secondary evidence tables are empty by construction — the
    // precedent's skip).
    assert!(
        !raw_table_dump(tmp.path(), "events").is_empty(),
        "the inert event is seeded"
    );

    let report = skip(&store, &client, &journal, &registry, 1, 2).await;
    assert!(report.sweep_ran, "the window sweep ran");
    assert_eq!(report.days.len(), 2, "both day units ran");

    // ZERO domain writes: every pinned table dump is byte-identical.
    for (table, pre) in &before {
        assert_eq!(
            raw_table_dump(tmp.path(), table),
            *pre,
            "table {table} must be byte-identical (the pass is flag-only)"
        );
    }
    // Non-vacuity of the RUN: the calendar advanced and the T9 pass
    // wrote its own row (the step-8 flag row exists).
    assert_eq!(get_current_day(&store).expect("current day"), Some(2));
    let rows = all_rows(&store);
    assert!(
        rows.iter()
            .any(|r| r.pass_id == "sim_sweep_d1_d2" && r.step_seq == 8),
        "the T9 step-8 row exists (the pass ran)"
    );
}

/// 0010-T6 design §5 protected invariants (the flag half): a thread
/// whose `ThreadDeadline::Event` points at a PLAYER-AGREED event is
/// flagged `protected_deadline: true` in BOTH sweep reports — and
/// NOTHING is adjusted (the flag is never an edit): the `threads` and
/// `events` table dumps are byte-identical across the run (the
/// deadline event's `scheduled_date` stays untouched). The control
/// half: a PC-PARTICIPANT obligation thread with a normal scheduled
/// deadline is treated like any other thread — its items carry
/// `protected_deadline: false` (the pinned JSON shape: the field is
/// ALWAYS present as a bool; threads are never protected,
/// protected.rs:31-33 — only the event-link category flags).
#[tokio::test]
async fn protected_deadline_flagged_never_adjusted() {
    let tmp = TempStore::new("protected-deadline");
    let store = tmp.create();
    let jroot = TempRoot::new("protected-deadline");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new((1..=2i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    // Giver + PC liveness fixtures (seed_bookkeeping_world's
    // character-seed line, verbatim — the pc id doubles as the
    // participant of the control thread; kind must match the id's
    // kind segment, characters/dal.rs:484).
    let baker = EntityId::parse("char.npc.baker").expect("valid fixture id");
    create_character(
        &store,
        &baker,
        "npc",
        CharacterProvenance::Campaign,
        None,
        "Baker",
        &json!({}),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
    let hero = pc();
    create_character(
        &store,
        &hero,
        "pc",
        CharacterProvenance::Campaign,
        None,
        "Hero",
        &json!({}),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed pc character");

    // The scope fixture the event builder anchors against
    // (threads.rs scope_fixture verbatim — `create_event` refuses an
    // unknown scope anchor).
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");

    // The PLAYER-AGREED event the protected thread's deadline points
    // at: scheduled day 0 — OVERDUE relative to the window end day 2
    // (strictly past; the deadline day itself is OnTrack).
    let agreed_event = EventRecord {
        event_id: EntityId::parse("event.main.fair-day").expect("valid fixture id"),
        scope_anchor: EntityId::parse("scope.region.theland").expect("valid fixture id"),
        scheduled_date: Date::try_from_day_number(0).expect("valid day number"),
        window_start: None,
        window_end: None,
        player_agreed: true,
        undecided: false,
        world_event: false,
        visibility: Visibility::Player,
        prereqs: vec![],
        resource_reqs: vec![],
    };
    create_event(&store, &agreed_event).expect("seed agreed event");

    // A fresh Pred condition per thread (ObjectiveCondition is not
    // Copy — each objective list takes ownership of its own).
    let pred_cond =
        || ObjectiveCondition::Pred(EntityId::parse("pred.check.anything").expect("valid id"));

    // The protected thread: an OPEN obligation-kind thread whose
    // deadline is the EVENT link above (the event's scheduled_date IS
    // the deadline, dal.rs gate_deadline).
    create_thread(
        &store,
        &EntityId::parse("thread.obligation.fair-favor").expect("valid fixture id"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &baker,
        &[],
        1,
        Some(ThreadDeadline::Event(agreed_event.event_id.clone())),
        Visibility::Player,
    )
    .expect("create protected thread");

    // The control thread: a PC-PARTICIPANT obligation thread with a
    // NORMAL scheduled deadline (day 5 — outside the window, not due).
    create_thread(
        &store,
        &EntityId::parse("thread.obligation.pc-favor").expect("valid fixture id"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &baker,
        &[hero],
        1,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(5).expect("valid day number"),
            window_start: None,
            window_end: None,
        }),
        Visibility::Player,
    )
    .expect("create pc-participant thread");

    // Snapshot the two tables the "never adjusted" pin covers.
    let threads_before = raw_table_dump(tmp.path(), "threads");
    let events_before = raw_table_dump(tmp.path(), "events");
    assert!(!events_before.is_empty(), "the agreed event is seeded");

    // T9b: the overdue PLAYER-AGREED event's player-facing schedule
    // flag makes the sweep pause at step 8's trailing RequestApproval
    // (the named error is pinned by the helper). The pause is a
    // SIGNAL: all eight sweep rows are SQL-autocommitted before it,
    // so every report-content pin below reads the full committed
    // state — and NOTHING was adjusted (the dumps stay byte-identical).
    skip_paused(&store, &client, &journal, &registry, 1, 2).await;

    // (a) The protected thread's report items carry
    //     `protected_deadline: true` — in BOTH sweep reports (the
    //     deadlines stage covers every open thread; the obligations
    //     stage is the obligation-kind subset), with the event's
    //     scheduled_date as the effective deadline day.
    let rows = all_rows(&store);
    let dl = rows
        .iter()
        .find(|r| r.pass_id == "sim_sweep_d1_d2" && r.rtype == "sim.bookkeeping_deadlines_clocks")
        .expect("sweep deadlines row");
    let ob = rows
        .iter()
        .find(|r| r.pass_id == "sim_sweep_d1_d2" && r.rtype == "sim.bookkeeping_obligations")
        .expect("sweep obligations row");
    let protected = "thread.obligation.fair-favor";
    let dl_items = dl.payload["deadlines_clocks"]["items"]
        .as_array()
        .expect("deadlines_clocks.items");
    let protected_dl: Vec<&Value> = dl_items
        .iter()
        .filter(|i| i["thread"] == json!(protected))
        .collect();
    assert!(
        !protected_dl.is_empty(),
        "the protected thread appears in the deadlines report"
    );
    for item in &protected_dl {
        assert_eq!(item["protected_deadline"], json!(true), "item {item}");
        assert_eq!(item["deadline_day"], json!(0), "item {item}");
        assert_eq!(item["deadline_status"], json!("overdue"), "item {item}");
    }
    // The overdue event-deadline thread emits the Overdue +
    // FailureProposal (filled 0) kinds (bookkeeping.rs:444-461) —
    // non-vacuity of the flag over REAL items.
    let dl_kinds: Vec<&str> = protected_dl
        .iter()
        .map(|i| i["kind"].as_str().expect("kind token"))
        .collect();
    assert!(dl_kinds.contains(&"overdue"), "kinds {dl_kinds:?}");
    assert!(dl_kinds.contains(&"failure_proposal"), "kinds {dl_kinds:?}");

    let ob_items = ob.payload["obligations"]["items"]
        .as_array()
        .expect("obligations.items");
    let protected_ob: Vec<&Value> = ob_items
        .iter()
        .filter(|i| i["thread"] == json!(protected))
        .collect();
    assert!(
        !protected_ob.is_empty(),
        "the protected thread appears in the obligations report"
    );
    for item in &protected_ob {
        assert_eq!(item["protected_deadline"], json!(true), "item {item}");
        assert_eq!(item["deadline_day"], json!(0), "item {item}");
        assert_eq!(item["deadline_status"], json!("overdue"), "item {item}");
    }
    let ob_kinds: Vec<&str> = protected_ob
        .iter()
        .map(|i| i["kind"].as_str().expect("kind token"))
        .collect();
    assert!(ob_kinds.contains(&"overdue"), "kinds {ob_kinds:?}");
    // Overdue ∧ objective not satisfied (the Pred condition never
    // satisfies) ⇒ the Unmet record rides too (bookkeeping.rs:541-546).
    assert!(ob_kinds.contains(&"unmet"), "kinds {ob_kinds:?}");

    // (b) NO adjustment: the threads table dump is byte-identical
    //     across the run, and the events table row for the deadline
    //     event is byte-identical (the deadline is untouched).
    assert_eq!(
        raw_table_dump(tmp.path(), "threads"),
        threads_before,
        "the threads table must be byte-identical (flag, never adjust)"
    );
    assert_eq!(
        raw_table_dump(tmp.path(), "events"),
        events_before,
        "the events table must be byte-identical (the deadline is untouched)"
    );

    // (c) The control thread — a PC-PARTICIPANT obligation thread with
    //     a normal scheduled deadline — is treated like any other
    //     thread: its items carry `protected_deadline: false` (the
    //     pinned JSON shape: the field is ALWAYS present as a bool;
    //     scheduled deadlines are never protected,
    //     protected.rs:31-33). Its Pred condition emits the
    //     CompletionBlockedUnverifiable note in both reports.
    let control = "thread.obligation.pc-favor";
    let control_dl: Vec<&Value> = dl_items
        .iter()
        .filter(|i| i["thread"] == json!(control))
        .collect();
    assert!(
        !control_dl.is_empty(),
        "the control thread appears in the deadlines report"
    );
    for item in &control_dl {
        assert_eq!(item["protected_deadline"], json!(false), "item {item}");
        assert_eq!(item["deadline_day"], json!(5), "item {item}");
        assert_eq!(item["deadline_status"], json!("on_track"), "item {item}");
        assert_eq!(
            item["kind"],
            json!("completion_blocked_unverifiable"),
            "item {item}"
        );
    }
    let control_ob: Vec<&Value> = ob_items
        .iter()
        .filter(|i| i["thread"] == json!(control))
        .collect();
    assert!(
        !control_ob.is_empty(),
        "the control thread appears in the obligations report"
    );
    for item in &control_ob {
        assert_eq!(item["protected_deadline"], json!(false), "item {item}");
        assert_eq!(item["deadline_day"], json!(5), "item {item}");
        assert_eq!(item["deadline_status"], json!("on_track"), "item {item}");
    }
}

// --- tests 12-13: 0010-T6 review fix 1 — the Event-deadline day-unit
// fold end-to-end (the batch day-unit COLLECT path): literal pins of the
// DUE and OVERDUE cases over ONE window, plus the deleted-deadline-event
// named failure with the no-partial-commit pin ------------------------------

/// The committed COLLECT row of one batched day (rtype `sim.day_start`,
/// the day pass's step-2 row — exactly ONE per day pass): the
/// `bookkeeping` payload fold is pinned from here.
fn collect_row(store: &Store, pass_id: &str) -> Value {
    all_rows(store)
        .iter()
        .find(|r| r.pass_id == pass_id && r.rtype == "sim.day_start")
        .unwrap_or_else(|| panic!("collect row for {pass_id}"))
        .payload
        .clone()
}

/// The `thread:kind` sequence of one report's items (the literal pin
/// shape): items are sorted by thread id, then in the planner's
/// declaration order within a thread.
fn item_keys(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .map(|i| {
            format!(
                "{}:{}",
                i["thread"].as_str().expect("thread token"),
                i["kind"].as_str().expect("kind token")
            )
        })
        .collect()
}

/// Pin the derived facts shared by EVERY item of one thread: the
/// deadline DAY literal (the linked event's scheduled_date — the fold
/// under test), the status-vs-day literal, and the shared invariants
/// (never protected — the events are not player-agreed — and the empty
/// clock: filled 0 of size 1).
fn pin_thread_facts(items: &[Value], thread: &str, deadline_day: i64, deadline_status: &str) {
    let scoped: Vec<&Value> = items
        .iter()
        .filter(|i| i["thread"] == json!(thread))
        .collect();
    assert!(!scoped.is_empty(), "the thread appears in the report");
    for item in scoped {
        assert_eq!(item["deadline_day"], json!(deadline_day), "item {item}");
        assert_eq!(
            item["deadline_status"],
            json!(deadline_status),
            "item {item}"
        );
        assert_eq!(item["protected_deadline"], json!(false), "item {item}");
        assert_eq!(item["filled"], json!(0), "item {item}");
        assert_eq!(item["size"], json!(1), "item {item}");
    }
}

/// 0010-T6 review fix 1 (the fold half): the Event-deadline day-unit
/// fold pinned END-TO-END through the batch day-unit COLLECT path — the
/// committed `sim_tick_d1`/`sim_tick_d2` `sim.day_start` rows carry the
/// `bookkeeping` payload with BOTH deadline cases over the SAME window
/// `[1, 2]` (literal pins throughout):
/// * DUE — thread `thread.obligation.event-due` links event
///   `event.main.fair-due` scheduled day 1: on day 1 the deadline day
///   falls within the window (`day_before < 1 <= day_after`) and the
///   obligations report emits the `due` kind with
///   `deadline_status: on_track` (the deadline day itself is OnTrack);
///   on day 2 the status flips to `overdue` (the status-vs-day
///   transition pin — and the `due` kind is gone: `1 < 1` is false).
/// * OVERDUE — thread `thread.obligation.event-overdue` links event
///   `event.main.fair-overdue` scheduled day 0: from day 1 on it is
///   strictly past the deadline day, emitting `overdue` (+
///   `failure_proposal` with filled 0, + `unmet` — the Pred condition
///   never satisfies).
/// Complements the sweep-row pin (`protected_deadline_flagged_never_adjusted`:
/// player_agreed=true, sweep rows): this world is player_agreed=false
/// (`protected_deadline: false` on EVERY item) and pins the per-day
/// COLLECT rows the batch driver commits. No PC participant: the fold
/// never reads participants (the pc id rides prompt slots only).
#[tokio::test]
async fn event_deadline_day_unit_collect_folds_due_and_overdue() {
    let tmp = TempStore::new("event-deadline-collect");
    let store = tmp.create();
    let jroot = TempRoot::new("event-deadline-collect");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new((1..=2i64).map(response).collect()));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    // Giver liveness fixture (seed_bookkeeping_world's character-seed
    // line, verbatim — kind must match the id's kind segment,
    // characters/dal.rs:484). No PC character: the pc id is never
    // looked up in the store (batch.rs LodInputs + lod.rs:316-317 —
    // id comparison only).
    let baker = EntityId::parse("char.npc.baker").expect("valid fixture id");
    create_character(
        &store,
        &baker,
        "npc",
        CharacterProvenance::Campaign,
        None,
        "Baker",
        &json!({}),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");

    // The scope fixture the event builder anchors against
    // (threads.rs scope_fixture verbatim — `create_event` refuses an
    // unknown scope anchor).
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");

    // The two deadline events (NOT player-agreed — the protected flag
    // stays false; the agreed half is the sweep pin's world).
    let due_event = EventRecord {
        event_id: EntityId::parse("event.main.fair-due").expect("valid fixture id"),
        scope_anchor: EntityId::parse("scope.region.theland").expect("valid fixture id"),
        scheduled_date: Date::try_from_day_number(1).expect("valid day number"),
        window_start: None,
        window_end: None,
        player_agreed: false,
        undecided: false,
        world_event: false,
        visibility: Visibility::Player,
        prereqs: vec![],
        resource_reqs: vec![],
    };
    create_event(&store, &due_event).expect("seed due event");
    let overdue_event = EventRecord {
        event_id: EntityId::parse("event.main.fair-overdue").expect("valid fixture id"),
        scope_anchor: EntityId::parse("scope.region.theland").expect("valid fixture id"),
        scheduled_date: Date::try_from_day_number(0).expect("valid day number"),
        window_start: None,
        window_end: None,
        player_agreed: false,
        undecided: false,
        world_event: false,
        visibility: Visibility::Player,
        prereqs: vec![],
        resource_reqs: vec![],
    };
    create_event(&store, &overdue_event).expect("seed overdue event");

    // A fresh Pred condition per thread (ObjectiveCondition is not
    // Copy — each objective list takes ownership of its own).
    let pred_cond =
        || ObjectiveCondition::Pred(EntityId::parse("pred.check.anything").expect("valid id"));

    // The DUE thread: deadline = the day-1 event.
    create_thread(
        &store,
        &EntityId::parse("thread.obligation.event-due").expect("valid fixture id"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &baker,
        &[],
        1,
        Some(ThreadDeadline::Event(due_event.event_id.clone())),
        Visibility::Player,
    )
    .expect("create due thread");

    // The OVERDUE thread: deadline = the day-0 event.
    create_thread(
        &store,
        &EntityId::parse("thread.obligation.event-overdue").expect("valid fixture id"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &baker,
        &[],
        1,
        Some(ThreadDeadline::Event(overdue_event.event_id.clone())),
        Visibility::Player,
    )
    .expect("create overdue thread");

    let report = skip(&store, &client, &journal, &registry, 1, 2).await;
    assert!(report.sweep_ran, "the window sweep ran");

    // Day 1: the day-1 deadline is DUE (0 < 1 <= 1) and OnTrack; the
    // day-0 deadline is already OVERDUE. Literal pins: the planner's
    // declaration order within a thread, threads sorted by id
    // ("event-due" < "event-overdue").
    let d1 = collect_row(&store, "sim_tick_d1");
    let d1_ob = d1["bookkeeping"]["obligations"]["items"]
        .as_array()
        .expect("obligations.items");
    assert_eq!(
        item_keys(d1_ob),
        vec![
            "thread.obligation.event-due:due",
            "thread.obligation.event-due:completion_blocked_unverifiable",
            "thread.obligation.event-overdue:overdue",
            "thread.obligation.event-overdue:completion_blocked_unverifiable",
            "thread.obligation.event-overdue:unmet",
        ],
        "day 1 obligations"
    );
    let d1_dl = d1["bookkeeping"]["deadlines_clocks"]["items"]
        .as_array()
        .expect("deadlines_clocks.items");
    assert_eq!(
        item_keys(d1_dl),
        vec![
            "thread.obligation.event-due:completion_blocked_unverifiable",
            "thread.obligation.event-overdue:overdue",
            "thread.obligation.event-overdue:failure_proposal",
            "thread.obligation.event-overdue:completion_blocked_unverifiable",
        ],
        "day 1 deadlines_clocks"
    );

    // Day 2: the status-vs-day TRANSITION — the day-1 deadline is now
    // strictly past (Overdue; the `due` kind is gone), so both threads
    // emit the identical overdue triple.
    let d2 = collect_row(&store, "sim_tick_d2");
    let d2_ob = d2["bookkeeping"]["obligations"]["items"]
        .as_array()
        .expect("obligations.items");
    assert_eq!(
        item_keys(d2_ob),
        vec![
            "thread.obligation.event-due:overdue",
            "thread.obligation.event-due:completion_blocked_unverifiable",
            "thread.obligation.event-due:unmet",
            "thread.obligation.event-overdue:overdue",
            "thread.obligation.event-overdue:completion_blocked_unverifiable",
            "thread.obligation.event-overdue:unmet",
        ],
        "day 2 obligations"
    );
    let d2_dl = d2["bookkeeping"]["deadlines_clocks"]["items"]
        .as_array()
        .expect("deadlines_clocks.items");
    assert_eq!(
        item_keys(d2_dl),
        vec![
            "thread.obligation.event-due:overdue",
            "thread.obligation.event-due:failure_proposal",
            "thread.obligation.event-due:completion_blocked_unverifiable",
            "thread.obligation.event-overdue:overdue",
            "thread.obligation.event-overdue:failure_proposal",
            "thread.obligation.event-overdue:completion_blocked_unverifiable",
        ],
        "day 2 deadlines_clocks"
    );

    // The derived facts per thread: the deadline DAY is the linked
    // event's scheduled_date literal (the fold under test), the status
    // tracks the day (on_track day 1 → overdue day 2 for the day-1
    // event; overdue from day 1 for the day-0 event), and the shared
    // invariants hold (never protected — player_agreed=false — empty
    // clock).
    pin_thread_facts(d1_ob, "thread.obligation.event-due", 1, "on_track");
    pin_thread_facts(d1_ob, "thread.obligation.event-overdue", 0, "overdue");
    pin_thread_facts(d1_dl, "thread.obligation.event-due", 1, "on_track");
    pin_thread_facts(d1_dl, "thread.obligation.event-overdue", 0, "overdue");
    pin_thread_facts(d2_ob, "thread.obligation.event-due", 1, "overdue");
    pin_thread_facts(d2_ob, "thread.obligation.event-overdue", 0, "overdue");
    pin_thread_facts(d2_dl, "thread.obligation.event-due", 1, "overdue");
    pin_thread_facts(d2_dl, "thread.obligation.event-overdue", 0, "overdue");
}

/// 0010-T6 review fix 1 (the error half): a thread whose
/// `ThreadDeadline::Event` points at a DELETED event is a NAMED
/// day-unit failure. `run_day_unit`'s deadline pre-read calls
/// `deadline_status` on every thread BEFORE anything is journaled or
/// committed (batch.rs:655-675), so the run fails with the exact named
/// error — step `day_unit`, the `UnknownDeadlineEvent` Display form
/// (threads/error.rs:149-151) — and the store is left pristine: zero
/// chronicle rows through a raw connection (committed state only) and
/// the calendar still at day 0 (no partial commit).
///
/// Reachability note (the task's error-branch rule): the driver-level
/// named error IS reachable and pinned here — but it surfaces from
/// `deadline_status` (threads/dal.rs:798-807), NOT from the hoisted
/// [`bookkeeping_effective_day`] pre-read: both run the identical
/// unknown-event derivation and `deadline_status` fails FIRST on every
/// driver path (tick day, batch day, sweep), so the hoisted helper's
/// own unknown-event/non-integer branches are unreachable via the
/// public API — a defensive mirror of the dal derivation only.
#[tokio::test]
async fn deleted_deadline_event_is_a_named_day_unit_failure() {
    let tmp = TempStore::new("deleted-deadline-event");
    let store = tmp.create();
    let jroot = TempRoot::new("deleted-deadline-event");
    let journal = journal_at(jroot.path());
    // No responses: the failure precedes ANY journaled model call.
    let transport = Arc::new(FakeTransport::new(vec![]));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    // Giver liveness fixture (seed_bookkeeping_world's character-seed
    // line, verbatim). No PC character: the failure precedes assembly,
    // and the pc id is never looked up in the store anyway.
    let baker = EntityId::parse("char.npc.baker").expect("valid fixture id");
    create_character(
        &store,
        &baker,
        "npc",
        CharacterProvenance::Campaign,
        None,
        "Baker",
        &json!({}),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");

    // The scope fixture the event builder anchors against
    // (threads.rs scope_fixture verbatim — `create_event` refuses an
    // unknown scope anchor).
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");

    // The doomed deadline event (day 0 — inside the window's past).
    let doomed_event = EventRecord {
        event_id: EntityId::parse("event.main.fair-day").expect("valid fixture id"),
        scope_anchor: EntityId::parse("scope.region.theland").expect("valid fixture id"),
        scheduled_date: Date::try_from_day_number(0).expect("valid day number"),
        window_start: None,
        window_end: None,
        player_agreed: false,
        undecided: false,
        world_event: false,
        visibility: Visibility::Player,
        prereqs: vec![],
        resource_reqs: vec![],
    };
    create_event(&store, &doomed_event).expect("seed event");

    let pred_cond =
        || ObjectiveCondition::Pred(EntityId::parse("pred.check.anything").expect("valid id"));
    create_thread(
        &store,
        &EntityId::parse("thread.obligation.event-fair").expect("valid fixture id"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &baker,
        &[],
        1,
        Some(ThreadDeadline::Event(doomed_event.event_id.clone())),
        Visibility::Player,
    )
    .expect("create thread");

    // Hard-delete the deadline event (delete_event takes NO thread-ref
    // check — the threads⇒events link carries no FK constraint; the
    // tombstone is irrelevant to the fold).
    delete_event(
        &store,
        &doomed_event.event_id,
        "test: the deadline event is deleted",
    )
    .expect("delete the deadline event");

    // DIRECT driver call (the `skip` helper expects success): pin the
    // exact named error — the driver_error("day_unit", …) shape over
    // the dal's UnknownDeadlineEvent Display form.
    let err = run_skip_window(
        &store,
        &client,
        &journal,
        &registry,
        1,
        2,
        CONFIG_NAME,
        &pc(),
        RULES,
        PC_STATE,
    )
    .await
    .expect_err("the deleted deadline event fails the run");
    assert_eq!(
        err.to_string(),
        "stage day_unit failed: deadline status: thread `thread.obligation.event-fair` links unknown deadline event `event.main.fair-day`",
        "the exact named error"
    );
    assert!(
        matches!(
            &err,
            PipelineError::StageFailed(FlowError::StageFailed {
                step: "day_unit",
                ..
            })
        ),
        "the failure carries the day_unit step: {err:?}"
    );

    // No partial commit: zero chronicle rows through a raw connection
    // (committed state only) and the calendar never advanced.
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"),
        0,
        "no partial commit"
    );
    assert_eq!(
        get_current_day(&store).expect("current day"),
        Some(0),
        "the calendar never advanced"
    );
}
