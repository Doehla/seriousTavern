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
//! stay byte-identical. Fully deterministic: FakeTransport only, fixed
//! journal clocks, no wall clock, no network (simulation_tick.rs
//! precedent).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::calendar::{get_current_day, init_play_state};
use serious_tavern::characters::{Provenance as CharacterProvenance, create_character};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter, Visibility};
use serious_tavern::flow::{Journal, JournalRecord};
use serious_tavern::ids::EntityId;
use serious_tavern::llm::{
    EnvFn, FakeTransport, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::memory::{SummaryRecord, list_summaries};
use serious_tavern::pipeline::PipelineError;
use serious_tavern::prompt_config::resolve;
use serious_tavern::simulation::{
    BatchReport, Disposition, LodTier, day_checkpoint_ref, run_skip_window, tick_pass_id,
};
use serious_tavern::store::Store;
use serious_tavern::store::refs::RefKind;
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
    // Row content pins: 10 rows (2 × 5 days), each row on its own day.
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 10);
    for row in &rows {
        assert_eq!(row.pass_id, tick_pass_id(row.day).expect("tick pass id"));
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
    // VERBATIM. The barrier committed: a raw reader sees all 10 rows.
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
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"), 10);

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
    // value ONLY (no extra rows anywhere; the barrier committed all of
    // them: a raw reader sees exactly 4).
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 4, "2 days × 2 pinned day-fact rows");
    for day in 1..=2i64 {
        let pass_id = tick_pass_id(day).expect("tick pass id");
        assert_eq!(pass_row_ids(tmp.path(), &pass_id), expected_ids(&pass_id));
    }
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"), 4);
}
