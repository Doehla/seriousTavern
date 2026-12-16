//! 0010-T2b integration suite: the day-tick driver (`run_day_tick`).
//! Three consecutive days own the calendar and commit one checkpoint
//! ref per day (test 1); re-running a pass id is idempotent — rows
//! replace, promotion skips on the content-hash gate, the journaled
//! call Reinjects with zero transport (test 2); the journal sidecar
//! alone reproduces a tick with an exhausted transport (test 3); and a
//! failed model phase never commits — no rows, no refs, no sidecar,
//! calendar untouched — with recovery converging to a never-failed
//! twin store (test 4). Test 5 (0010-T5 §5 item 5) pins the LOD seam:
//! the `sim.report` `steps` slot carries the manifest verbatim, the
//! empty world's items slot is empty, and a re-run Reinjects an
//! identical manifest at zero transport. Fully deterministic:
//! FakeTransport only, fixed journal clocks, no wall clock, no network
//! (compaction.rs:14-15 precedent).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::arcs::{ArcStatus, LinkedEventRef, create_arc};
use serious_tavern::calendar::{Date, get_current_day, init_play_state};
use serious_tavern::characters::{Provenance as CharacterProvenance, create_character};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter, Visibility};
use serious_tavern::flow::{FlowError, Journal, JournalRecord};
use serious_tavern::ids::EntityId;
use serious_tavern::llm::{
    EnvFn, FakeTransport, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::memory::list_summaries;
use serious_tavern::pipeline::PipelineError;
use serious_tavern::prompt_config::resolve;
use serious_tavern::simulation::{
    Disposition, LodTier, TickReport, day_checkpoint_ref, run_day_tick, tick_pass_id,
};
use serious_tavern::store::refs::RefKind;
use serious_tavern::store::{EventRecord, Store, create_event, get_event};
use serious_tavern::threads::{
    ObjectiveCondition, ThreadDeadline, ThreadStatus, append_thread_progress, create_thread,
};

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule);
/// copied from tests/wiring.rs:39-66 with the `st-simtick-` prefix.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-simtick-{}-{}-{}.doltlite",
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

/// Test-scoped temp journal root (wiring.rs TempRoot pattern): unique
/// per test, removed on drop.
struct TempRoot {
    dir: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "st-simtick-journal-{}-{}-{}",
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

/// One profile "p" wired to the Simulation role (the tick's only role);
/// FakeTransport ignores the URL, so the endpoint is a placeholder
/// (wiring.rs:115-132 pattern — that registry wires the turn roles).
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

/// Canned chat shape (wiring.rs:164-171): choices[0].message.content.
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

/// The four pinned chronicle ids of one tick pass (steps 2/4/5/6 —
/// collect/reconcile/summarize/emit; steps 0/1/3 emit no rows).
fn expected_ids(pass_id: &str) -> Vec<String> {
    vec![
        format!("{pass_id}#2"),
        format!("{pass_id}#4"),
        format!("{pass_id}#5"),
        format!("{pass_id}#6"),
    ]
}

/// One day-tick through the driver (the brief-pinned 9-arg surface).
async fn tick(
    store: &Store,
    client: &LlmClient,
    journal: &Journal,
    registry: &Registry,
    pass_id: &str,
) -> TickReport {
    run_day_tick(
        store,
        client,
        journal,
        registry,
        pass_id,
        CONFIG_NAME,
        &pc(),
        RULES,
        PC_STATE,
    )
    .await
    .expect("run_day_tick")
}

// --- test 1: three consecutive days own the calendar (§7.1, §7.4) -------

#[tokio::test]
async fn three_day_tick_runs_and_owns_the_calendar() {
    let tmp = TempStore::new("three-day");
    let store = tmp.create();
    let jroot = TempRoot::new("three-day");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new(vec![
        response(1),
        response(2),
        response(3),
    ]));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    let mut reports = Vec::new();
    for day in 1..=3i64 {
        let pass_id = tick_pass_id(day).expect("tick pass id");
        reports.push(tick(&store, &client, &journal, &registry, &pass_id).await);
    }

    // One transport call per day — nothing else reaches the model.
    assert_eq!(transport.requests().len(), 3);
    // The calendar is the driver's: day 0 → day 3, one day per tick.
    assert_eq!(get_current_day(&store).expect("current day"), Some(3));

    // One checkpoint ref per simulated day, exactly (no strays).
    let refs = store
        .list_refs(Some(RefKind::Checkpoint))
        .expect("list refs");
    let expected: BTreeSet<String> = (1..=3i64)
        .map(|day| {
            day_checkpoint_ref(day)
                .expect("day ref")
                .as_str()
                .to_string()
        })
        .collect();
    let names: BTreeSet<String> = refs.iter().map(|r| r.name.as_str().to_string()).collect();
    assert_eq!(names, expected);
    assert_eq!(refs.len(), 3);

    for (idx, report) in reports.iter().enumerate() {
        let day = idx as i64 + 1;
        let pass_id = tick_pass_id(day).expect("tick pass id");
        // Report shape: day ownership + the deterministic ref.
        assert_eq!(report.pass_id, pass_id);
        assert_eq!(report.day_before, day - 1);
        assert_eq!(report.day_after, day);
        assert_eq!(report.simulated_output, narrative(day));
        assert!(report.promoted, "day {day} must promote a tier-1 summary");
        assert_eq!(
            report.checkpoint.ref_name,
            day_checkpoint_ref(day).expect("day ref")
        );
        assert_eq!(report.chronicle_ids, expected_ids(&pass_id));
        // Committed rows: exactly the four pinned ids, in step order.
        assert_eq!(pass_row_ids(tmp.path(), &pass_id), expected_ids(&pass_id));
    }

    // Row content pins: 12 rows (4 × 3 days), each row on its own day.
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 12);
    for row in &rows {
        assert_eq!(row.pass_id, tick_pass_id(row.day).expect("tick pass id"));
        assert_eq!(row.scope, "simulation");
        assert_eq!(row.visibility, Visibility::Gm);
    }
    // Provenance split (§6): derived boundary/flag rows are Authored;
    // model-derived summary/report rows are Simulated.
    for row in rows
        .iter()
        .filter(|r| r.rtype == "sim.day_start" || r.rtype == "sim.flag")
    {
        assert_eq!(row.provenance, Provenance::Authored);
    }
    for row in rows
        .iter()
        .filter(|r| r.rtype == "sim.summary" || r.rtype == "sim.report")
    {
        assert_eq!(row.provenance, Provenance::Simulated);
    }
    // The daily summary row carries the model output VERBATIM.
    for day in 1..=3i64 {
        let row = rows
            .iter()
            .find(|r| r.day == day && r.rtype == "sim.summary")
            .expect("summary row");
        assert_eq!(row.payload["daily_summary"], json!(narrative(day)));
    }
    // The barrier committed: committed state is visible to a raw reader.
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"), 12);
}

// --- test 2: re-run of the same pass ids is idempotent (§7.4) ------------

#[tokio::test]
async fn rerunning_same_pass_ids_is_idempotent() {
    let tmp = TempStore::new("rerun");
    let store = tmp.create();
    let jroot = TempRoot::new("rerun");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new(vec![
        response(1),
        response(2),
        response(3),
    ]));
    let client = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    // Interleaved per day: re-run each pass BEFORE the calendar moves
    // on — a re-run of an OLD pass after the calendar advanced is a
    // day gap, not an idempotent replay (tick.rs:437-449 day ownership).
    for day in 1..=3i64 {
        let pass_id = tick_pass_id(day).expect("tick pass id");
        let report = tick(&store, &client, &journal, &registry, &pass_id).await;
        let committed = raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle");
        let replay = tick(&store, &client, &journal, &registry, &pass_id).await;
        // Zero extra transport: the journaled call Reinjects.
        assert_eq!(transport.requests().len(), day as usize, "day {day}");
        // The replay matches the first run on every identity field ...
        assert_eq!(replay.pass_id, report.pass_id);
        assert_eq!(replay.day_before, report.day_before);
        assert_eq!(replay.day_after, report.day_after);
        assert_eq!(replay.simulated_output, report.simulated_output);
        assert_eq!(replay.chronicle_ids, report.chronicle_ids);
        // ... but promotion skips on the content-hash gate.
        assert!(report.promoted);
        assert!(!replay.promoted, "re-run of day {day} must skip promotion");
        // Rows replace, never duplicate: committed count is unchanged.
        assert_eq!(
            raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"),
            committed,
            "re-run of day {day} must not add rows"
        );
    }

    // Final state: calendar at day 3, exactly three day refs.
    assert_eq!(get_current_day(&store).expect("current day"), Some(3));
    let refs = store
        .list_refs(Some(RefKind::Checkpoint))
        .expect("list refs");
    let expected: BTreeSet<String> = (1..=3i64)
        .map(|day| {
            day_checkpoint_ref(day)
                .expect("day ref")
                .as_str()
                .to_string()
        })
        .collect();
    let names: BTreeSet<String> = refs.iter().map(|r| r.name.as_str().to_string()).collect();
    assert_eq!(names, expected);
    assert_eq!(refs.len(), 3, "one ref per day, no duplicates");

    // Tier-1 summaries: exactly one row per day ({pass}#0), no duplicates.
    let summaries = list_summaries(&store, Some(1), None).expect("list summaries");
    assert_eq!(summaries.len(), 3);
    for (idx, row) in summaries.iter().enumerate() {
        let day = idx as i64 + 1;
        assert_eq!(row.summary_id, format!("sim_tick_d{day}#0"));
        assert_eq!(row.content, narrative(day));
        assert_eq!(row.day, day);
    }

    // Total transport across first + replay runs: three calls, zero replays.
    assert_eq!(transport.requests().len(), 3);
}

// --- test 3: journal replay makes zero transport calls (§9.2 item 3) ----

#[tokio::test]
async fn journal_replay_makes_zero_transport_calls() {
    let tmp = TempStore::new("replay");
    let store = tmp.create();
    let jroot = TempRoot::new("replay");
    let journal = journal_at(jroot.path());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    // First run: one live call, recorded in the sidecar.
    let good = Arc::new(FakeTransport::new(vec![response(1)]));
    let good_client = client(good.clone());
    let pass_id = tick_pass_id(1).expect("tick pass id");
    let first = tick(&store, &good_client, &journal, &registry, &pass_id).await;
    assert_eq!(good.requests().len(), 1);

    // Re-run with an EXHAUSTED transport: every live call would fail —
    // a successful re-run proves the journal alone served the call.
    let bad = Arc::new(FakeTransport::new(vec![]));
    let bad_client = client(bad.clone());
    let second = tick(&store, &bad_client, &journal, &registry, &pass_id).await;

    assert_eq!(bad.requests().len(), 0, "replay must make zero calls");
    assert_eq!(good.requests().len(), 1, "no extra live calls");
    assert_eq!(second.pass_id, pass_id);
    assert_eq!(second.day_before, 0);
    assert_eq!(second.day_after, 1);
    assert_eq!(second.simulated_output, narrative(1));
    assert_eq!(second.simulated_output, first.simulated_output);
    assert!(!second.promoted, "content-hash gate skips re-promotion");

    // The sidecar holds exactly ONE observation: the journaled call at
    // step 3, with the pinned bindings (profile/model/fixed clock).
    let path = sidecar(jroot.path(), &pass_id);
    let text = fs::read_to_string(&path).expect("sidecar exists");
    let records: Vec<JournalRecord> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<JournalRecord>(line).expect("valid record"))
        .collect();
    assert_eq!(records.len(), 1, "exactly one journaled observation");
    let rec = &records[0];
    assert_eq!(rec.pass_id, pass_id);
    assert_eq!(rec.step_seq, 3);
    assert_eq!(rec.profile_id, "p");
    assert_eq!(rec.model, "m");
    assert_eq!(rec.timestamp, "t0");
    assert_eq!(rec.output.as_str(), Some(narrative(1).as_str()));
}

// --- test 4: a failed phase never commits; recovery converges (§5, §9) ---

#[tokio::test]
async fn failed_phase_never_commits_and_recovery_converges() {
    // The failing store: both attempts of the bounded re-invoke die.
    let tmp = TempStore::new("fail");
    let store = tmp.create();
    let jroot = TempRoot::new("fail");
    let journal = journal_at(jroot.path());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    let failing = Arc::new(FakeTransport::with_statuses(vec![(500, json!({})); 2]));
    let failing_client = client(failing.clone());
    let pass_id = tick_pass_id(1).expect("tick pass id");
    let err = run_day_tick(
        &store,
        &failing_client,
        &journal,
        &registry,
        &pass_id,
        CONFIG_NAME,
        &pc(),
        RULES,
        PC_STATE,
    )
    .await
    .expect_err("the failing pass must fail");
    // The named exhaustion failure — exactly two requests, no loop.
    assert!(
        matches!(err, PipelineError::ReInvokeExhausted),
        "got {err:?}"
    );
    assert_eq!(failing.requests().len(), 2);

    // NOTHING committed: no refs, no rows, no sidecar, calendar intact.
    let refs = store
        .list_refs(Some(RefKind::Checkpoint))
        .expect("list refs");
    assert!(refs.is_empty(), "a failed pass anchors no ref");
    assert_eq!(get_current_day(&store).expect("current day"), Some(0));
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"), 0);
    assert!(!sidecar(jroot.path(), &pass_id).exists(), "no sidecar");
    assert!(journal.lookup(&pass_id, 3).expect("lookup").is_none());

    // Recovery: the SAME pass id with a working transport converges.
    let good = Arc::new(FakeTransport::new(vec![response(1)]));
    let good_client = client(good.clone());
    let recovered = tick(&store, &good_client, &journal, &registry, &pass_id).await;
    assert_eq!(good.requests().len(), 1);
    assert_eq!(recovered.day_before, 0);
    assert_eq!(recovered.day_after, 1);
    assert!(recovered.promoted);
    assert_eq!(get_current_day(&store).expect("current day"), Some(1));
    let refs = store
        .list_refs(Some(RefKind::Checkpoint))
        .expect("list refs");
    assert_eq!(refs.len(), 1);
    assert_eq!(
        refs[0].name.as_str(),
        day_checkpoint_ref(1).expect("day ref").as_str()
    );
    assert_eq!(pass_row_ids(tmp.path(), &pass_id), expected_ids(&pass_id));
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert_eq!(row.day, 1);
        assert_eq!(row.scope, "simulation");
    }
    // Provenance split (§6): boundary/flag rows Authored, model-derived
    // summary/report rows Simulated — the same contract test 1 pins.
    for row in rows
        .iter()
        .filter(|r| r.rtype == "sim.day_start" || r.rtype == "sim.flag")
    {
        assert_eq!(row.provenance, Provenance::Authored);
    }
    for row in rows
        .iter()
        .filter(|r| r.rtype == "sim.summary" || r.rtype == "sim.report")
    {
        assert_eq!(row.provenance, Provenance::Simulated);
    }

    // The twin: a store that NEVER failed. Recovery must converge to it.
    let twin_tmp = TempStore::new("twin");
    let twin = twin_tmp.create();
    let twin_jroot = TempRoot::new("twin");
    let twin_journal = journal_at(twin_jroot.path());
    init_play_state(&twin, 0).expect("init play state");
    let twin_transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let twin_client = client(twin_transport.clone());
    let clean = tick(&twin, &twin_client, &twin_journal, &registry, &pass_id).await;

    // Convergence: identical committed state (rows + tier-1 summaries).
    // Commit hashes are excluded — they differ across two DB files by
    // construction (identity keys on content, never commit hashes).
    assert_eq!(all_rows(&store), all_rows(&twin));
    assert_eq!(
        list_summaries(&store, Some(1), None).expect("summaries"),
        list_summaries(&twin, Some(1), None).expect("summaries")
    );
    // The clean run's report matches the recovered run's.
    assert_eq!(clean.pass_id, recovered.pass_id);
    assert_eq!(clean.chronicle_ids, recovered.chronicle_ids);
    assert_eq!(clean.simulated_output, recovered.simulated_output);
    assert_eq!(clean.day_before, recovered.day_before);
    assert_eq!(clean.day_after, recovered.day_after);
}

// --- test 5: the LOD manifest rides the EMIT steps slot + Reinjects ---------

/// §5 item 5 (0010-T5): the tick's `sim.report` `steps` slot carries the
/// LOD manifest VERBATIM (the serde value of `TickReport.manifest` —
/// the manifest replaces the static stage-name list); a seeded world
/// puts the character in the manifest (Background tier at the default
/// budget, cost = the BG skeleton golden); the EMPTY world's items slot
/// is the empty list; and a re-run of the same pass id Reinjects the
/// journaled call at zero transport with an IDENTICAL manifest (the
/// planner is pure — the world did not change).
#[tokio::test]
async fn lod_manifest_rides_emit_steps_slot_and_reinjects() {
    // Store A: one seeded character — the manifest's single candidate.
    let tmp = TempStore::new("lod-seam");
    let store = tmp.create();
    let jroot = TempRoot::new("lod-seam");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client_a = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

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

    let pass_id = tick_pass_id(1).expect("tick pass id");
    let report = tick(&store, &client_a, &journal, &registry, &pass_id).await;

    // The report carries the manifest: exactly the seeded character,
    // Background tier (no deadline/clock/protected pressure), simulated
    // at the default budget, cost = the BG skeleton golden (11 tokens:
    // "bookkeeping note: char.npc.baker [sources: ]" = 44 chars).
    assert_eq!(report.manifest.items.len(), 1);
    let item = &report.manifest.items[0];
    assert_eq!(item.entity, "char.npc.baker");
    assert_eq!(item.tier, LodTier::Background);
    assert_eq!(item.disposition, Disposition::Simulated);
    assert_eq!(item.demoted_from, None);
    assert!(item.source_ids.is_empty(), "plain chars carry no sources");
    assert_eq!(item.budget_consumed, 11);
    assert_eq!(report.manifest.total_consumed, 11);
    assert_eq!(report.manifest.demotion_count, 0);
    // The binding is the resolved template's content hash.
    let template = resolve(&store, CONFIG_NAME, Role::Simulation).expect("resolve template");
    assert_eq!(item.profile_binding, template.content_hash);

    // The EMIT row (step 6, rtype sim.report) carries the SAME manifest
    // in its `steps` slot — the serde value, byte-identical to the
    // report's manifest.
    let rows_a = all_rows(&store);
    let emit = rows_a
        .iter()
        .find(|r| r.rtype == "sim.report")
        .expect("emit row");
    assert_eq!(emit.pass_id, pass_id);
    assert_eq!(emit.step_seq, 6, "the emit row is step 6");
    assert_eq!(
        emit.payload["steps"],
        serde_json::to_value(&report.manifest).expect("manifest serializes")
    );
    // The rest of the emit payload is the untouched T2 contract.
    assert_eq!(emit.payload["digest_items"], json!([]));
    assert_eq!(emit.payload["awareness"], "deferred");

    // Re-run the SAME pass id: the journaled call Reinjects — zero
    // extra transport, IDENTICAL manifest (pure planner, unchanged
    // world), rows replace.
    let replay = tick(&store, &client_a, &journal, &registry, &pass_id).await;
    assert_eq!(transport.requests().len(), 1, "Reinject at zero transport");
    assert_eq!(
        replay.manifest, report.manifest,
        "manifest is deterministic"
    );
    assert!(
        journal.lookup(&pass_id, 3).expect("lookup").is_some(),
        "the journaled observation is recorded"
    );

    // Store B: the EMPTY world — no characters/orgs/threads/arcs, no
    // player-agreed events ⇒ the manifest covers NOTHING and the steps
    // slot's items list is the empty list (still the manifest shape).
    let tmp2 = TempStore::new("lod-seam-empty");
    let store2 = tmp2.create();
    let jroot2 = TempRoot::new("lod-seam-empty");
    let journal2 = journal_at(jroot2.path());
    let transport2 = Arc::new(FakeTransport::new(vec![response(1)]));
    let client_b = client(transport2.clone());
    init_play_state(&store2, 0).expect("init play state");

    let pass_id2 = tick_pass_id(1).expect("tick pass id");
    let report2 = tick(&store2, &client_b, &journal2, &registry, &pass_id2).await;
    assert!(
        report2.manifest.items.is_empty(),
        "empty world, empty manifest"
    );
    let rows_b = all_rows(&store2);
    let emit2 = rows_b
        .iter()
        .find(|r| r.rtype == "sim.report")
        .expect("emit row");
    assert_eq!(emit2.payload["steps"]["items"], json!([]));
    assert_eq!(
        emit2.payload["steps"],
        serde_json::to_value(&report2.manifest).expect("manifest serializes")
    );
}

// --- test 6/7 fixtures: 0010-T6 bookkeeping seam -------------------------------

/// A grammar-valid `thread.progress` record fixture (threads.rs
/// `prog_rec` precedent): word-segment scope (the strict §1.2 grammar —
/// only the RTYPE grammar was relaxed, 0008-T2-R1), literal day, typed
/// visibility/provenance. The payload parses strictly at BOTH
/// boundaries (the append gate + the driver's window pre-read,
/// 0008-D4: a corrupt row fails, never skips).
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

/// Seed one live character (giver/participant liveness fixture —
/// threads.rs seed_char precedent) and return its id.
fn seed_baker(store: &Store) -> EntityId {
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
    baker
}

// --- test 6: the T6 bookkeeping seam — reports ride sim.day_start ------------

/// 0010-T6 §5 item 2 (TICK seam, part B1): the `sim.day_start` row
/// carries the `bookkeeping` key (§3.5 — T5 manifest precedent: no new
/// stage, no step renumbering, the collect row's identity UNCHANGED)
/// with BOTH itemized reports over the driver-preloaded state: a
/// completion record (every condition satisfied ∧ clock full — the
/// full-log projection is the read source, §5.2:863-866), the
/// overdue + failure-proposal + blocked-note triple (Overdue strictly
/// past the effective day — the deadline day itself is OnTrack; Overdue
/// ∧ filled==0 PROPOSES failure, never auto-fails; a `Pred` condition
/// blocks auto-completion — unverifiable until T8/T9), and the
/// obligation subset view (Due within the window + FulfillmentProposal).
/// The other three rows keep their T2/T5 shapes; a re-run Reinjects the
/// journaled call at zero transport with byte-identical rows (the
/// reports are PURE functions of the preloaded state — the world did
/// not change).
#[tokio::test]
async fn bookkeeping_reports_ride_day_start_and_reinject_identically() {
    let tmp = TempStore::new("bookkeeping-seam");
    let store = tmp.create();
    let jroot = TempRoot::new("bookkeeping-seam");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client_a = client(transport.clone());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    let baker = seed_baker(&store);

    // The seed chronicle record: a `chronicle` objective condition's
    // `(pass_id, step_seq)` PK must EXIST at thread-creation time
    // (gate_objective — the log is the liveness source).
    chronicle::append(
        &store,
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

    // Three OPEN threads (report order is by thread id — the planner
    // sorts defensively; "obligation" < "quest"):
    // * `favor-due` — obligation, deadline day 1 (the day_after itself:
    //   OnTrack, DUE in the window), clock 1/1 filled ⇒ completion +
    //   fulfillment proposal.
    // * `complete-me` — quest, deadline day 5 (OnTrack, not due),
    //   clock 2/2 filled ⇒ completion.
    // * `overdue-failed` — quest, deadline day 0 (strictly past ⇒
    //   Overdue), clock 0/1 ⇒ failure proposal; a `Pred` condition
    //   blocks auto-completion with a named note.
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
        &store,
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
        &store,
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
        &store,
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

    // Progress increments on day 1 (inside the tick's window — the
    // FULL-LOG projection is the T6 read source either way): favor-due
    // fills 1/1, complete-me fills 2/2, overdue-failed stays 0.
    append_thread_progress(
        &store,
        &prog_rec("progpass", 1, 1, "thread.obligation.favor-due", 1),
    )
    .expect("seed progress");
    append_thread_progress(
        &store,
        &prog_rec("progpass", 2, 1, "thread.quest.complete-me", 1),
    )
    .expect("seed progress");
    append_thread_progress(
        &store,
        &prog_rec("progpass", 3, 1, "thread.quest.complete-me", 1),
    )
    .expect("seed progress");

    let pass_id = tick_pass_id(1).expect("tick pass id");
    let report = tick(&store, &client_a, &journal, &registry, &pass_id).await;
    assert_eq!(report.day_before, 0);
    assert_eq!(report.day_after, 1);

    // The collect row: UNCHANGED identity (step 2, rtype `sim.day_start`,
    // Authored, Gm, scope simulation, day = day_after) + the §3.5
    // payload — the `bookkeeping` key folds ALL reports (concrete
    // expected items; the wire names are pinned by the report structs'
    // serde impls). The T7 pair (0010-T7 §4.2) folds ADDITIVELY: this
    // fixture's window `[1, 1]` contains the three day-1 `thread.progress`
    // seeds (source_count 3) but NO edges ⇒ propagation/drift are the
    // pinned empty reports. The T8 trio (0010-T8 §4.2) folds
    // ADDITIVELY: this fixture has no owned items / org stock ⇒ empty
    // resource drift; the three day-1 threads drive the pinned plot
    // review; no events/arcs/characters in the horizon ⇒ empty
    // consistency.
    let rows = all_rows(&store);
    let day_start = rows
        .iter()
        .find(|r| r.rtype == "sim.day_start")
        .expect("collect row");
    assert_eq!(day_start.pass_id, pass_id);
    assert_eq!(day_start.step_seq, 2, "the collect row is step 2");
    assert_eq!(day_start.day, 1);
    assert_eq!(day_start.scope, "simulation");
    assert_eq!(day_start.provenance, Provenance::Authored);
    assert_eq!(day_start.visibility, Visibility::Gm);
    assert_eq!(
        day_start.payload,
        json!({
            "day_before": 0,
            "day_after": 1,
            "event_ids": [],
            "bookkeeping": {
                "deadlines_clocks": { "items": [
                    {
                        "thread": "thread.obligation.favor-due",
                        "kind": "completion",
                        "filled": 1,
                        "size": 1,
                        "deadline_status": "on_track",
                        "deadline_day": 1,
                        "protected_deadline": false,
                        "evidence": ["chronicle:seedpass#1"],
                    },
                    {
                        "thread": "thread.quest.complete-me",
                        "kind": "completion",
                        "filled": 2,
                        "size": 2,
                        "deadline_status": "on_track",
                        "deadline_day": 5,
                        "protected_deadline": false,
                        "evidence": ["chronicle:seedpass#1"],
                    },
                    {
                        "thread": "thread.quest.overdue-failed",
                        "kind": "overdue",
                        "filled": 0,
                        "size": 1,
                        "deadline_status": "overdue",
                        "deadline_day": 0,
                        "protected_deadline": false,
                        "evidence": [],
                    },
                    {
                        "thread": "thread.quest.overdue-failed",
                        "kind": "failure_proposal",
                        "filled": 0,
                        "size": 1,
                        "deadline_status": "overdue",
                        "deadline_day": 0,
                        "protected_deadline": false,
                        "evidence": [],
                    },
                    {
                        "thread": "thread.quest.overdue-failed",
                        "kind": "completion_blocked_unverifiable",
                        "filled": 0,
                        "size": 1,
                        "deadline_status": "overdue",
                        "deadline_day": 0,
                        "protected_deadline": false,
                        "evidence": ["pred:pred.state.anything"],
                    },
                ] },
                "obligations": { "items": [
                    {
                        "thread": "thread.obligation.favor-due",
                        "kind": "due",
                        "filled": 1,
                        "size": 1,
                        "deadline_status": "on_track",
                        "deadline_day": 1,
                        "protected_deadline": false,
                        "evidence": [],
                    },
                    {
                        "thread": "thread.obligation.favor-due",
                        "kind": "fulfillment_proposal",
                        "filled": 1,
                        "size": 1,
                        "deadline_status": "on_track",
                        "deadline_day": 1,
                        "protected_deadline": false,
                        "evidence": ["chronicle:seedpass#1"],
                    },
                ] },
                "propagation": {
                    "appends": [],
                    "evidence": [],
                    "hearer_count": 0,
                    "source_count": 3,
                },
                "drift": {
                    "appends": [],
                    "drifted": 0,
                    "proposals": [],
                    "proposed": 0,
                    "skipped": 0,
                },
                "resource_drift": {
                    "drift_count": 0,
                    "items": [],
                    "none_count": 0,
                },
                "plot_review": {
                    "advance_count": 2,
                    "assessments": [
                        {
                            "subject_kind": "thread",
                            "subject_id": "thread.obligation.favor-due",
                            "kind": "advance_proposal",
                            "player_adjacent": false,
                            "evidence": ["chronicle:seedpass#1"],
                        },
                        {
                            "subject_kind": "thread",
                            "subject_id": "thread.quest.complete-me",
                            "kind": "advance_proposal",
                            "player_adjacent": false,
                            "evidence": ["chronicle:seedpass#1"],
                        },
                        {
                            "subject_kind": "thread",
                            "subject_id": "thread.quest.overdue-failed",
                            "kind": "pred_blocked_flag",
                            "player_adjacent": false,
                            "evidence": ["pred:pred.state.anything"],
                        },
                    ],
                    "pred_blocked_count": 1,
                    "stall_count": 0,
                    "wake_count": 0,
                },
                "consistency": {
                    "conflict_count": 0,
                    "dangling_count": 0,
                    "dead_npc_count": 0,
                    "flags": [],
                },
            },
        }),
        "the §3.5 bookkeeping payload is deterministic",
    );

    // T9b: the flag row's payload is now the REAL T9 report (0010-T9b
    // §1b — this placeholder pin is the §3.7 forced update); the other
    // three rows keep their T2/T5 shapes, and the report's steps slot
    // stays the T5 manifest shape. No-events world ⇒ empty
    // flags/proposals; window/day pinned to the simulated day; routed
    // stays the sorted merged A7 passthrough array (exact report JSON
    // is pinned by the T9 seam tests below).
    assert_eq!(pass_row_ids(tmp.path(), &pass_id), expected_ids(&pass_id));
    let flag = rows
        .iter()
        .find(|r| r.rtype == "sim.flag")
        .expect("flag row");
    assert_eq!(flag.step_seq, 4);
    assert_eq!(flag.provenance, Provenance::Authored);
    assert_eq!(
        flag.payload["window"],
        json!([1, 1]),
        "window = (day_after, day_after) — the pinned single-day window"
    );
    assert_eq!(flag.payload["day"], json!(1), "day = day_after");
    assert_eq!(
        flag.payload["flags"],
        json!([]),
        "no-events world ⇒ no schedule flags"
    );
    assert_eq!(
        flag.payload["proposals"],
        json!([]),
        "no-events world ⇒ no schedule proposals"
    );
    assert!(
        flag.payload["routed"].is_array(),
        "routed stays the sorted merged passthrough array"
    );
    let summary = rows
        .iter()
        .find(|r| r.rtype == "sim.summary")
        .expect("summary row");
    assert_eq!(summary.step_seq, 5);
    assert_eq!(summary.provenance, Provenance::Simulated);
    assert_eq!(summary.payload, json!({ "daily_summary": narrative(1) }));
    let emit = rows
        .iter()
        .find(|r| r.rtype == "sim.report")
        .expect("emit row");
    assert_eq!(emit.step_seq, 6);
    assert_eq!(emit.provenance, Provenance::Simulated);
    assert_eq!(emit.payload["digest_items"], json!([]));
    assert_eq!(emit.payload["awareness"], "deferred");
    assert!(
        emit.payload["steps"]["items"].is_array(),
        "the steps slot stays the T5 manifest shape"
    );

    // Replay: the journaled call Reinjects — zero extra transport,
    // byte-identical rows (pure reports over an unchanged world), the
    // content-hash gate skips re-promotion (the test-2 pattern).
    let exhausted = Arc::new(FakeTransport::new(vec![]));
    let replay = tick(
        &store,
        &client(exhausted.clone()),
        &journal,
        &registry,
        &pass_id,
    )
    .await;
    assert_eq!(exhausted.requests().len(), 0, "Reinject at zero transport");
    assert_eq!(transport.requests().len(), 1, "no extra live calls");
    assert_eq!(replay.pass_id, pass_id);
    assert_eq!(replay.day_before, 0);
    assert_eq!(replay.day_after, 1);
    assert_eq!(replay.simulated_output, narrative(1));
    assert!(!replay.promoted, "content-hash gate skips re-promotion");
    assert_eq!(all_rows(&store), rows, "rows replace byte-identically");
}

// --- test 7: the progress window pins the day_range boundary (first pin) -------

/// 0010-T6 §4.1 B1 (TICK seam): the driver's progress-window pre-read
/// builds `RecordFilter { day_range: Some((day_before, day_after)),
/// rtype: Some("thread.progress"), .. }` — and NO prior test pinned
/// `day_range` inclusivity anywhere (filter.rs builds
/// `day >= ? AND day <= ?`). This is the FIRST boundary pin: the window
/// is INCLUSIVE BOTH ENDS — the `day_before` and `day_after` rows are
/// PRESENT, the `day_before−1` and `day_after+1` rows are ABSENT —
/// mirroring `list_events_scheduled_between` (store/event.rs:746-768)
/// exactly, the convention the driver's day-events preload rides
/// (pinned in tests/events.rs). The window rows ride the shared §3.2
/// input contract as an invariant carrier (the T6 stages read the
/// full-log projection — the log is authoritative, so the window never
/// changes a report), which is why the pin is at the filter level: the
/// SAME query shape the driver issues.
#[test]
fn thread_progress_window_pins_day_range_inclusivity() {
    let tmp = TempStore::new("progress-window");
    let store = tmp.create();
    let baker = seed_baker(&store);
    create_thread(
        &store,
        &EntityId::parse("thread.quest.window-pin").expect("valid fixture id"),
        &ThreadStatus::Open,
        &[ObjectiveCondition::Pred(
            EntityId::parse("pred.state.anything").expect("valid fixture id"),
        )],
        &baker,
        &[],
        1,
        None,
        Visibility::Player,
    )
    .expect("create window-pin thread");

    // One progress row per day 0..=3 (the append gate checks thread
    // liveness only — the day is caller-supplied data; chronicle's
    // validate never checks it against the calendar).
    for (step, day) in [(1usize, 0i64), (2, 1), (3, 2), (4, 3)] {
        append_thread_progress(
            &store,
            &prog_rec("winpass", step, day, "thread.quest.window-pin", 1),
        )
        .expect("seed progress row");
    }

    // The driver's exact filter for window (day_before, day_after) =
    // (1, 2): BOTH bound days present (the first-ever inclusivity pin),
    // day_before−1 = 0 and day_after+1 = 3 absent. query() orders by
    // day, pass_id, step_seq — deterministic.
    let window = |from: i64, to: i64| -> Vec<ChronicleRecord> {
        chronicle::query(
            &store,
            &RecordFilter {
                day_range: Some((from, to)),
                rtype: Some("thread.progress".to_string()),
                ..Default::default()
            },
            None,
        )
        .expect("query")
    };
    let rows = window(1, 2);
    assert_eq!(
        rows.iter()
            .map(|r| (r.pass_id.clone(), r.step_seq, r.day))
            .collect::<Vec<_>>(),
        vec![
            ("winpass".to_string(), 2usize, 1i64),
            ("winpass".to_string(), 3usize, 2i64),
        ],
        "day_range is inclusive both ends; day_before−1/day_after+1 excluded"
    );

    // The lower-bound pin from the other side: window (0, 1) carries
    // day 0 (the day_before itself) and day 1 (the day_after itself).
    let rows01 = window(0, 1);
    assert_eq!(rows01.iter().map(|r| r.day).collect::<Vec<_>>(), vec![0, 1]);

    // The rtype filter admits ONLY thread.progress rows (the day_range
    // itself is the pin — this store holds no other rtype).
    assert!(rows.iter().all(|r| r.rtype == "thread.progress"));
}

// --- test 8+: T9b reconcile seam — the report payload, the §1e notify
// condition, and the §2c PC-attended binding -------------------------------

/// Shared fixture for the T9b seam tests: play state + a live PC
/// character (the arc-participation gate's liveness source) + one scope
/// instance (the event anchor's liveness source).
fn seed_schedule_world(store: &Store) {
    init_play_state(store, 0).expect("init play state");
    create_character(
        store,
        &pc(),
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
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
}

/// One R1-violating event: scheduled day 5 with `window_start` day 10 ⇒
/// before-start window violation ⇒ the planner flags it and proposes a
/// move to the nearest bound (day 10). Outside the tick's day window
/// ([0, 1]) — the day-events preload never sees it.
fn seed_r1_event(store: &Store, raw: &str) {
    create_event(
        store,
        &EventRecord {
            event_id: EntityId::parse(raw).expect("valid event id"),
            scope_anchor: EntityId::parse("scope.region.theland").expect("anchor"),
            scheduled_date: Date::try_from_day_number(5).expect("day 5"),
            window_start: Some(Date::try_from_day_number(10).expect("day 10")),
            window_end: None,
            player_agreed: false,
            undecided: false,
            world_event: false,
            visibility: Visibility::Player,
            prereqs: vec![],
            resource_reqs: vec![],
        },
    )
    .expect("seed r1 event");
}

/// 0010-T9b §1e + §3 (pinned accept): a player-facing schedule flag
/// (§2c binding: an ACTIVE arc the PC participates in links the event)
/// ⇒ `RequestApproval` rides the reconcile step's effects LAST ⇒ the
/// runner pauses ⇒ the driver terminates the invocation with the NAMED
/// Paused error (pause = signal, not gate). The checkpoint barrier
/// never runs: zero committed rows; A1: zero domain writes either way.
/// The simulate call (step 3 < 4) ran before the pause.
#[tokio::test]
async fn reconcile_pauses_the_pass_on_player_facing_flags() {
    let tmp = TempStore::new("t9b-pause");
    let store = tmp.create();
    let jroot = TempRoot::new("t9b-pause");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client = client(transport.clone());
    let registry = registry();
    seed_schedule_world(&store);
    seed_r1_event(&store, "event.main.r1-pause");
    create_arc(
        &store,
        &EntityId::parse("arc.main.kindling").expect("valid arc id"),
        &ArcStatus::Active,
        &[pc()],
        &[pc()],
        &[LinkedEventRef::Event(
            EntityId::parse("event.main.r1-pause").expect("valid event id"),
        )],
        None,
        None,
        Visibility::Player,
    )
    .expect("seed active pc arc");

    let pass_id = tick_pass_id(1).expect("tick pass id");
    let result = run_day_tick(
        &store,
        &client,
        &journal,
        &registry,
        &pass_id,
        CONFIG_NAME,
        &pc(),
        RULES,
        PC_STATE,
    )
    .await;
    let PipelineError::StageFailed(FlowError::StageFailed { step, message }) =
        result.expect_err("the player-facing flag pauses the pass")
    else {
        panic!("the Paused outcome rides the named day_tick stage failure");
    };
    assert_eq!(step, "day_tick");
    assert_eq!(
        message, "pass paused at step 4",
        "resume_step = RECONCILE_STEP (the tick's 0-based step index)"
    );
    // The checkpoint barrier NEVER ran (§3b): no checkpoint ref for the
    // pass and no calendar advance. The named error above IS the signal
    // (pause = signal, not gate); apply/re-invocation is caller-driven.
    let refs = store
        .list_refs(Some(RefKind::Checkpoint))
        .expect("list refs");
    assert!(refs.is_empty(), "the barrier never ran: no checkpoint ref");
    assert_eq!(
        get_current_day(&store).expect("current day"),
        Some(0),
        "the barrier never ran: no calendar advance"
    );
    // A1: notify, not gate — the domain is untouched either way.
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM events"), 1);
    // The simulate step (3) ran BEFORE the pause (4): one live call.
    assert_eq!(transport.requests().len(), 1);
    // Characterization pin (CORRECTS §3b's mechanism claim): the
    // pre-pause chronicle rows (#2 collect, #4 reconcile) REMAIN
    // VISIBLE. The PipelineCommitExecutor upsert path
    // (pipeline/wiring.rs:243-312) writes via a bare `store().query()`
    // BEFORE DoltStoreExecutor sees the effect, so no pass txn is ever
    // opened and each upsert autocommits at the SQL level. What the
    // never-run barrier withholds is the dolt versioning commit, the
    // checkpoint ref, and the calendar advance — pre-existing wiring
    // behavior, NOT introduced by T9b (fixing it is out of scope).
    assert_eq!(
        pass_row_ids(tmp.path(), &pass_id),
        vec![format!("{pass_id}#2"), format!("{pass_id}#4")],
        "the pre-pause rows survive as unversioned working-set state"
    );
}

/// 0010-T9b §1b/§1c (item 8 payload + item 11): the reconcile row
/// carries the REAL `ScheduleAdjustmentReport` (window/day pinned, the
/// R1 flag + day-10 move proposal over the seeded violation), and the
/// pass is FLAG/PROPOSE-ONLY — the event row is byte-identical after
/// the tick (zero domain writes). NO arc ⇒ the flag is NOT
/// player-facing ⇒ NO RequestApproval ⇒ the pass completes (§1e
/// iff-condition, negative arm).
#[tokio::test]
async fn reconcile_report_payload_and_zero_domain_writes() {
    let tmp = TempStore::new("t9b-report");
    let store = tmp.create();
    let jroot = TempRoot::new("t9b-report");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client = client(transport.clone());
    let registry = registry();
    seed_schedule_world(&store);
    seed_r1_event(&store, "event.main.r1-report");
    let event_id = EntityId::parse("event.main.r1-report").expect("valid event id");
    let event_before = get_event(&store, &event_id)
        .expect("read")
        .expect("seeded event");

    let pass_id = tick_pass_id(1).expect("tick pass id");
    let report = tick(&store, &client, &journal, &registry, &pass_id).await;
    assert_eq!(report.day_after, 1, "no pause ⇒ the pass completes");

    let rows = all_rows(&store);
    let flag = rows
        .iter()
        .find(|r| r.rtype == "sim.flag")
        .expect("flag row");
    assert_eq!(flag.step_seq, 4);
    assert_eq!(flag.provenance, Provenance::Authored);
    assert_eq!(flag.payload["window"], json!([1, 1]));
    assert_eq!(flag.payload["day"], json!(1));
    let flags = flag.payload["flags"].as_array().expect("flags array");
    assert_eq!(flags.len(), 1, "the R1 violation is flagged");
    assert_eq!(flags[0]["target"], json!("event.main.r1-report"));
    assert_eq!(
        flags[0]["player_facing"],
        json!(false),
        "no arc ⇒ no marking"
    );
    assert!(
        flags[0]["evidence"][0]
            .as_str()
            .expect("evidence token")
            .starts_with("r1_window_violation"),
        "the rule token pins the detection"
    );
    let proposals = flag.payload["proposals"]
        .as_array()
        .expect("proposals array");
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0]["target"], json!("event.main.r1-report"));
    assert_eq!(
        proposals[0]["change"]["new_scheduled_date"],
        json!(10),
        "the move targets the nearest bound"
    );
    assert_eq!(proposals[0]["player_facing"], json!(false));
    assert!(flag.payload["routed"].is_array(), "routed stays an array");

    // Item 11: ZERO domain writes — the event row is byte-identical
    // (flag/propose-only, A1), and the pass committed normally (no
    // pause ⇒ the checkpoint barrier ran).
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM events"), 1);
    let event_after = get_event(&store, &event_id).expect("read").expect("event");
    assert_eq!(event_before, event_after, "the domain row is untouched");
    assert!(raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle") > 0);
}

/// 0010-T9b §2c (recorded binding): `pc_attended` = events linked to
/// ACTIVE arcs the PC participates in. The status filter (Active only —
/// Proposed is not yet live) and the participation filter BOTH exclude
/// here: a PROPOSED arc with the PC as participant and an ACTIVE arc
/// WITHOUT the PC ⇒ NEITHER event is pc_attended ⇒ both R1 flags stay
/// `player_facing: false` ⇒ no RequestApproval ⇒ the pass completes
/// (the positive arm — the pause — is the test above).
#[tokio::test]
async fn pc_attended_binding_requires_active_arc_and_pc_participation() {
    let tmp = TempStore::new("t9b-binding");
    let store = tmp.create();
    let jroot = TempRoot::new("t9b-binding");
    let journal = journal_at(jroot.path());
    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client = client(transport.clone());
    let registry = registry();
    seed_schedule_world(&store);
    seed_r1_event(&store, "event.main.r1-proposed");
    seed_r1_event(&store, "event.main.r1-nopc");
    let baker = seed_baker(&store);
    // Arc 1: PROPOSED + PC participant — the STATUS filter excludes it.
    create_arc(
        &store,
        &EntityId::parse("arc.main.proposed").expect("valid arc id"),
        &ArcStatus::Proposed,
        &[pc()],
        &[pc()],
        &[LinkedEventRef::Event(
            EntityId::parse("event.main.r1-proposed").expect("valid event id"),
        )],
        None,
        None,
        Visibility::Player,
    )
    .expect("seed proposed arc");
    // Arc 2: ACTIVE but the participant is the BAKER — the
    // PARTICIPATION filter excludes it.
    create_arc(
        &store,
        &EntityId::parse("arc.main.nopc").expect("valid arc id"),
        &ArcStatus::Active,
        std::slice::from_ref(&baker),
        std::slice::from_ref(&baker),
        &[LinkedEventRef::Event(
            EntityId::parse("event.main.r1-nopc").expect("valid event id"),
        )],
        None,
        None,
        Visibility::Player,
    )
    .expect("seed active non-pc arc");

    let pass_id = tick_pass_id(1).expect("tick pass id");
    let report = tick(&store, &client, &journal, &registry, &pass_id).await;
    assert_eq!(report.day_after, 1, "no pause ⇒ the pass completes");
    let rows = all_rows(&store);
    let flag = rows
        .iter()
        .find(|r| r.rtype == "sim.flag")
        .expect("flag row");
    let flags = flag.payload["flags"].as_array().expect("flags array");
    assert_eq!(flags.len(), 2, "both R1 violations are flagged");
    for entry in flags {
        assert_eq!(
            entry["player_facing"],
            json!(false),
            "the §2c binding excludes both arcs"
        );
    }
}
