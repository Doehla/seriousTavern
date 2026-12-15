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

use serious_tavern::calendar::{get_current_day, init_play_state};
use serious_tavern::characters::{Provenance as CharacterProvenance, create_character};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter, Visibility};
use serious_tavern::flow::{Journal, JournalRecord};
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
use serious_tavern::store::Store;
use serious_tavern::store::refs::RefKind;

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
