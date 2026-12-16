//! 0010-T7 SEAM integration suite: the pure T7a planners
//! ([`plan_propagation`]/[`plan_drift`]) wired into the batch window
//! sweep (steps 3/4) and the tick + batch day-unit daily fold
//! (`collect_stage`), under the EXISTING `bookkeeping` payload key
//! (additive `propagation`/`drift` keys — design 0010-T7 §4.2). Pins
//! design §5 items 1-7: plausible-hearer propagation materialization
//! (beliefs + evidence rows, subject round-trip), player-adjacent
//! drift = proposal only (edge table byte-identical), distant drift =
//! mutation (exactly one evolution row; the edges table is NEVER
//! column-updated — OQ-T7-3), append-only replay-exactness (rerun
//! converges; pure planners deterministic), atomicity/convergence
//! across a transport failure (T6 midwindow mirror), planner purity
//! (day-stamp-only divergence), and the guard boundary (partial sweep
//! rows ⇒ the sweep reruns to convergence; M1/M2 skip semantics).
//! Fully deterministic: FakeTransport only, fixed journal clocks, no
//! wall clock, no network (simulation_batch.rs precedent).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::beliefs::{BeliefStance, BeliefSubject, get_belief};
use serious_tavern::calendar::{Date, get_current_day, init_play_state};
use serious_tavern::characters::{Provenance as CharacterProvenance, create_character};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter, Visibility};
use serious_tavern::edges::{create_edge, evolution_for_edge};
use serious_tavern::flow::{FlowError, Journal};
use serious_tavern::ids::EntityId;
use serious_tavern::llm::{
    EnvFn, FakeTransport, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::pipeline::PipelineError;
use serious_tavern::simulation::{run_skip_window, tick_pass_id};
use serious_tavern::store::{EventRecord, Store, create_event, delete_event};
use serious_tavern::threads::{
    ObjectiveCondition, ThreadDeadline, ThreadStatus, create_thread, update_thread,
};

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule);
/// simulation_batch.rs template with the `st-simt7seam-` prefix.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-simt7seam-{}-{}-{}.doltlite",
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

/// Test-scoped temp journal root: unique per test, removed on drop
/// (simulation_batch.rs TempRoot template).
struct TempRoot {
    dir: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "st-simt7seam-journal-{}-{}-{}",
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

// --- driver fixtures (simulation_batch.rs templates, verbatim shapes) -----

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
/// never conflate two days' summaries.
fn narrative(day: i64) -> String {
    format!("Day {day}: the road runs quiet; a hooded stranger watches from the pines.")
}

/// Canned chat shape (wiring.rs pattern): choices[0].message.content.
fn response(day: i64) -> Value {
    json!({ "choices": [{ "message": { "content": narrative(day) } }] })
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

/// One profile "p" wired to the Simulation role; FakeTransport ignores
/// the URL, so the endpoint is a placeholder (simulation_batch.rs
/// registry pattern).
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

/// One skip-window run through the driver (the brief-pinned 10-arg
/// surface).
async fn skip(
    store: &Store,
    client: &LlmClient,
    journal: &Journal,
    registry: &Registry,
    start: i64,
    end: i64,
) -> serious_tavern::simulation::BatchReport {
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

// --- observation helpers (simulation_batch.rs templates) -------------------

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
/// chronicle.rs pattern): proves the checkpoint barrier actually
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

/// Raw dump of one table through a raw engine connection (committed
/// state only): every row serialized as `columns|values` (Debug-
/// rendered), sorted for determinism. The no-mutation pin surface:
/// byte-comparable across a run (simulation_batch.rs template).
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

// --- T7 world fixtures ------------------------------------------------------

fn eid(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("grammar-valid fixture id")
}

/// One seed character (endpoint liveness fixture for `create_edge`);
/// the kind segment MUST equal the id's second segment (characters DAL
/// gate).
fn seed_char(store: &Store, id: &str) {
    let id = eid(id);
    create_character(
        store,
        &id,
        id.kind(),
        CharacterProvenance::Campaign,
        None,
        "seed",
        &json!({}),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
}

/// Declare the shared scope kind + one instance (the scope fixture
/// pattern: kind BEFORE instance; `create_edge`'s scope_ref gate needs
/// a LIVE instance). Split so a multi-instance fixture declares the
/// kind exactly once (duplicate-refusal).
fn seed_scope_kind(store: &Store) {
    store
        .declare_scope_kind("town", None, "Towns and parishes")
        .expect("declare scope kind");
}

fn seed_scope_instance(store: &Store, instance: &str) {
    store
        .declare_scope_instance(instance, "town", None, "a seeded town scope")
        .expect("declare scope instance");
}

/// One seeded ally edge (scope-anchored; `create_edge` validation order
/// applies — endpoints/scope must already be live).
fn seed_edge(store: &Store, id: &str, from: &str, to: &str, scope: &str, strength: i64) {
    create_edge(
        store,
        &eid(id),
        "ally",
        &eid(from),
        &eid(to),
        false,
        "ally",
        Some(strength),
        "gm",
        Some(&eid(scope)),
        None,
        &[],
    )
    .expect("create edge");
}

/// One seed chronicle record (the propagation source): Player-visible,
/// Authored, day 1 — inside every test window.
fn seed_record(store: &Store, step: usize, scope: &str, text: &str) {
    chronicle::append(
        store,
        &ChronicleRecord {
            pass_id: "seedrec".to_string(),
            step_seq: step,
            day: 1,
            scope: scope.to_string(),
            rtype: "scene.note".to_string(),
            payload: json!({ "text": text }),
            visibility: Visibility::Player,
            provenance: Provenance::Authored,
        },
    )
    .expect("seed chronicle record");
}

// Scope instance ids shared by the fixtures below.
const SCOPE_MAIN: &str = "scope.town.main";
const SCOPE_SIDE: &str = "scope.town.side";

// Pinned OQ-T7-5 digest literals (sha256 of "{pass}|{step}|{holder}",
// first 32 hex chars, `p`-prefixed) — independently recomputed.
const BELIEF_ALIA_S1: &str = "belief.prop.p901e0dd05a7448150b5a233f5ccaa0c2";
const BELIEF_BOB_S1: &str = "belief.prop.pc318bbeb9c80eafdc64f3b3de42e3f65";
const BELIEF_CARA_S2: &str = "belief.prop.pc8dad61639af03c1b04bd94f6cd2cc84";
const BELIEF_DAN_S2: &str = "belief.prop.p171a8fb3ad19c6f100856e9d6adf0e69";
const BELIEF_PC_S2: &str = "belief.prop.pb354c84cf155aa45b2bd70a156d4c0f7";
// --- §5 item 1: plausible-hearer propagation materialization ----------------

/// The full materialization pin (design §5 item 1, A4/A8/A9): the
/// day-unit fold propagates every scope-matching record to its edge
/// endpoints (5 appends + 5 evidence), drift mutates the two DISTANT
/// edges (bounded ±1, pinned digests) and PROPOSES the pc-adjacent one
/// (M1/M2: nothing skipped on a fresh world); the sweep window then
/// sees the whole window with EVERYTHING converged (empty appends,
/// skipped=2, proposal re-derived). Domain: 5 beliefs + 5 evidence +
/// 2 evolution rows, chronicle-tagged subjects round-tripping, and the
/// edges table NEVER column-updated (OQ-T7-3).
#[tokio::test]
async fn fold_and_sweep_materialize_propagation_and_drift() {
    let tmp = TempStore::new("t7-seam-1");
    let store = tmp.create();
    let jroot = TempRoot::new("t7-seam-1");
    let journal = journal_at(jroot.path());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");

    // World: five characters, one scope kind + two instances, three
    // edges (two distant, one pc-adjacent), two day-1 seed records.
    for c in [
        "char.alia.red",
        "char.bob.blue",
        "char.cara.green",
        "char.dan.gray",
        "char.pc.hero",
    ] {
        seed_char(&store, c);
    }
    seed_scope_kind(&store);
    seed_scope_instance(&store, SCOPE_MAIN);
    seed_scope_instance(&store, SCOPE_SIDE);
    seed_edge(
        &store,
        "rel.edge.main",
        "char.alia.red",
        "char.bob.blue",
        SCOPE_MAIN,
        3,
    );
    seed_edge(
        &store,
        "rel.edge.town",
        "char.cara.green",
        "char.dan.gray",
        SCOPE_SIDE,
        1,
    );
    seed_edge(
        &store,
        "rel.edge.pc",
        "char.pc.hero",
        "char.cara.green",
        SCOPE_SIDE,
        2,
    );
    seed_record(
        &store,
        1,
        SCOPE_MAIN,
        "alia and bob share news at the main square",
    );
    seed_record(
        &store,
        2,
        SCOPE_SIDE,
        "cara, dan and the PC meet at the side gate",
    );

    // OQ-T7-3 pin surface: the edges table BEFORE the run.
    let edges_before = raw_table_dump(tmp.path(), "edges");

    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client = client(transport);
    // T9b: the re-derived pc drift proposal is player-adjacent ⇒
    // routed ⇒ player-facing ⇒ the sweep pauses at step 8's trailing
    // RequestApproval (the named error is pinned by the helper); the
    // day fold committed normally before the pause, so every row pin
    // below reads the full committed state.
    skip_paused(&store, &client, &journal, &registry, 1, 1).await;

    // The day fold (step-2 row): the EXISTING `bookkeeping` key carries
    // the additive T7 pair — concrete wire pins (design §3.5/§4.2).
    let pass_id = tick_pass_id(1).expect("tick pass id");
    let rows = all_rows(&store);
    let day_start = rows
        .iter()
        .find(|r| r.rtype == "sim.day_start")
        .expect("collect row");
    assert_eq!(day_start.pass_id, pass_id);
    assert_eq!(day_start.step_seq, 2, "the collect row is step 2");
    let bk = &day_start.payload["bookkeeping"];
    // Additivity pin: the T6 pair survives alongside the T7 pair.
    assert!(bk.get("deadlines_clocks").is_some(), "T6 keys survive");
    assert!(bk.get("obligations").is_some(), "T6 keys survive");
    assert_eq!(
        bk["propagation"],
        json!({
            "appends": [
                { "belief_id": BELIEF_ALIA_S1, "pass_id": "seedrec", "step_seq": 1,
                  "holder": "char.alia.red", "stance": "uncertain",
                  "scope_anchor": SCOPE_MAIN, "visibility": "player" },
                { "belief_id": BELIEF_BOB_S1, "pass_id": "seedrec", "step_seq": 1,
                  "holder": "char.bob.blue", "stance": "uncertain",
                  "scope_anchor": SCOPE_MAIN, "visibility": "player" },
                { "belief_id": BELIEF_CARA_S2, "pass_id": "seedrec", "step_seq": 2,
                  "holder": "char.cara.green", "stance": "uncertain",
                  "scope_anchor": SCOPE_SIDE, "visibility": "player" },
                { "belief_id": BELIEF_DAN_S2, "pass_id": "seedrec", "step_seq": 2,
                  "holder": "char.dan.gray", "stance": "uncertain",
                  "scope_anchor": SCOPE_SIDE, "visibility": "player" },
                { "belief_id": BELIEF_PC_S2, "pass_id": "seedrec", "step_seq": 2,
                  "holder": "char.pc.hero", "stance": "uncertain",
                  "scope_anchor": SCOPE_SIDE, "visibility": "player" },
            ],
            "evidence": [
                { "belief_id": BELIEF_ALIA_S1, "seq": 1, "pass_id": "seedrec",
                  "step_seq": 1, "provenance": "simulated" },
                { "belief_id": BELIEF_BOB_S1, "seq": 1, "pass_id": "seedrec",
                  "step_seq": 1, "provenance": "simulated" },
                { "belief_id": BELIEF_CARA_S2, "seq": 1, "pass_id": "seedrec",
                  "step_seq": 2, "provenance": "simulated" },
                { "belief_id": BELIEF_DAN_S2, "seq": 1, "pass_id": "seedrec",
                  "step_seq": 2, "provenance": "simulated" },
                { "belief_id": BELIEF_PC_S2, "seq": 1, "pass_id": "seedrec",
                  "step_seq": 2, "provenance": "simulated" },
            ],
            "hearer_count": 5,
            "source_count": 2,
        }),
        "the day fold's propagation report: appends sorted by record then \
         holder, evidence zipped by index, first slot 1, simulated (§5 item 1)",
    );
    assert_eq!(
        bk["drift"],
        json!({
            "appends": [
                { "edge_id": "rel.edge.main", "seq": 1, "day": 1, "kind": null,
                  "strength": 4, "note": "sim drift" },
                { "edge_id": "rel.edge.town", "seq": 1, "day": 1, "kind": null,
                  "strength": 0, "note": "sim drift" },
            ],
            "drifted": 2,
            "proposals": [
                { "edge_id": "rel.edge.pc",
                  "reason": "player-adjacent: proposal + approval only" },
            ],
            "proposed": 1,
            "skipped": 0,
        }),
        "the day fold's drift report: edges sorted by id, bounded ±1 by the \
         pinned digests (main +1, town -1), pc proposal-only (§5 items 2-3)",
    );

    // The sweep window [1,1]: EIGHT rows under the window-scoped pass
    // id (T6 steps 1/2 + T7 steps 3/4 + T8 steps 5/6/7 + T9 step 8 —
    // the guard's completeness set). T9b PAUSE SEMANTICS: the trailing
    // RequestApproval pauses the sweep BEFORE the commit barrier, so
    // the eight rows ride the WORKING SET — visible via the store
    // handle (the content pins below read them) — while the DURABLE
    // raw state holds nothing (a fresh connection sees no sweep rows).
    let sweep_pass = "sim_sweep_d1_d1";
    assert_eq!(
        pass_row_ids(tmp.path(), sweep_pass),
        Vec::<String>::new(),
        "the paused sweep commits nothing durably (the barrier never ran)"
    );
    let mut sweep_steps: Vec<usize> = rows
        .iter()
        .filter(|r| r.pass_id == sweep_pass)
        .map(|r| r.step_seq)
        .collect();
    sweep_steps.sort_unstable();
    assert_eq!(
        sweep_steps,
        (1..=8usize).collect::<Vec<_>>(),
        "the working set materializes the full eight-row completeness set"
    );
    let prop_row = rows
        .iter()
        .find(|r| r.rtype == "sim.bookkeeping_propagation")
        .expect("propagation sweep row");
    assert_eq!(prop_row.pass_id, sweep_pass);
    assert_eq!(prop_row.step_seq, 3, "propagation is sweep step 3");
    assert_eq!(prop_row.day, 1, "the sweep row day = the window end");
    // §3.5 pin: T7 report rows are SIMULATED (the deliberate divergence
    // from T6's Authored — flagged in the seam report).
    assert_eq!(prop_row.provenance, Provenance::Simulated);
    assert_eq!(prop_row.visibility, Visibility::Gm);
    assert_eq!(
        prop_row.payload,
        json!({
            "day_before": 1,
            "day_after": 1,
            "window": [1, 1],
            "propagation": { "appends": [], "evidence": [],
                             "hearer_count": 0, "source_count": 4 },
        }),
        "the sweep window counts ALL four day-1 records (2 seed + 2 tick \
         rows) but every belief skip has converged (§4.3)"
    );
    let drift_row = rows
        .iter()
        .find(|r| r.rtype == "sim.bookkeeping_drift")
        .expect("drift sweep row");
    assert_eq!(drift_row.pass_id, sweep_pass);
    assert_eq!(drift_row.step_seq, 4, "drift is sweep step 4");
    assert_eq!(drift_row.day, 1);
    assert_eq!(drift_row.provenance, Provenance::Simulated);
    assert_eq!(drift_row.visibility, Visibility::Gm);
    assert_eq!(
        drift_row.payload,
        json!({
            "day_before": 1,
            "day_after": 1,
            "window": [1, 1],
            "drift": { "appends": [], "drifted": 0,
                       "proposals": [
                           { "edge_id": "rel.edge.pc",
                             "reason": "player-adjacent: proposal + approval only" },
                       ],
                       "proposed": 1, "skipped": 2 },
        }),
        "M1/M2: both day-1 drift rows are already recorded ⇒ skipped=2; \
         the pc proposal RE-DERIVES every run (never skipped)"
    );

    // Domain materialization: exactly 5 beliefs + 5 evidence + 2
    // evolution rows, and the edges table is byte-identical (OQ-T7-3:
    // drift appends evolution rows, NEVER updates the edge column).
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM beliefs"), 5);
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM belief_evidence"),
        5
    );
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM edge_evolution"),
        2
    );
    assert_eq!(
        raw_table_dump(tmp.path(), "edges"),
        edges_before,
        "OQ-T7-3: drift never touches the edges table"
    );

    // Subject round-trip: the chronicle-tagged subject cell parses back
    // through the strict reader, with the pinned holder/stance/anchor.
    let alia = get_belief(&store, &eid(BELIEF_ALIA_S1), None)
        .expect("get_belief")
        .expect("alia belief exists");
    assert_eq!(
        alia.subject,
        BeliefSubject::Chronicle {
            pass_id: "seedrec".to_string(),
            step_seq: 1,
        }
    );
    assert_eq!(alia.holder, eid("char.alia.red"));
    assert_eq!(alia.stance, BeliefStance::Uncertain);
    assert_eq!(alia.scope_anchor, Some(eid(SCOPE_MAIN)));
    assert_eq!(alia.visibility, Visibility::Player);
    assert_eq!(
        alia.evidence,
        vec![serious_tavern::beliefs::BeliefEvidenceLink {
            seq: 1,
            pass_id: "seedrec".to_string(),
            step_seq: 1,
            provenance: Provenance::Simulated,
        }]
    );
    // The other four beliefs exist under their pinned ids (the digests
    // ARE the pin; one representative per source record suffices).
    for id in [BELIEF_BOB_S1, BELIEF_CARA_S2, BELIEF_DAN_S2, BELIEF_PC_S2] {
        assert!(
            get_belief(&store, &eid(id), None)
                .expect("get_belief")
                .is_some(),
            "belief {id} materialized"
        );
    }

    // Evolution rows: exactly the two pinned drift appends, first slot.
    let main_evo = evolution_for_edge(&store, &eid("rel.edge.main")).expect("evolution_for_edge");
    assert_eq!(
        main_evo,
        vec![serious_tavern::edges::EvolutionEntry {
            edge_id: eid("rel.edge.main"),
            seq: 1,
            day: 1,
            kind: None,
            strength: Some(4),
            note: Some("sim drift".to_string()),
        }]
    );
    let town_evo = evolution_for_edge(&store, &eid("rel.edge.town")).expect("evolution_for_edge");
    assert_eq!(town_evo.len(), 1);
    assert_eq!(town_evo[0].strength, Some(0));
    assert_eq!(town_evo[0].note.as_deref(), Some("sim drift"));
    // The pc-adjacent edge got NO evolution row (proposal-only, §5 item 2).
    assert!(
        evolution_for_edge(&store, &eid("rel.edge.pc"))
            .expect("evolution_for_edge")
            .is_empty()
    );
}

// --- shared T7 world + convergence-twin fixtures (the two tests below) -----

/// The window-scoped sweep pass id for window [1,1].
const SWEEP_PASS_D1_D1: &str = "sim_sweep_d1_d1";

/// The shared T7 world (the materialization test's world, verbatim):
/// five characters, one scope kind + two instances, three edges (two
/// distant, one pc-adjacent), two day-1 seed records.
fn seed_t7_world(store: &Store) {
    for c in [
        "char.alia.red",
        "char.bob.blue",
        "char.cara.green",
        "char.dan.gray",
        "char.pc.hero",
    ] {
        seed_char(store, c);
    }
    seed_scope_kind(store);
    seed_scope_instance(store, SCOPE_MAIN);
    seed_scope_instance(store, SCOPE_SIDE);
    seed_edge(
        store,
        "rel.edge.main",
        "char.alia.red",
        "char.bob.blue",
        SCOPE_MAIN,
        3,
    );
    seed_edge(
        store,
        "rel.edge.town",
        "char.cara.green",
        "char.dan.gray",
        SCOPE_SIDE,
        1,
    );
    seed_edge(
        store,
        "rel.edge.pc",
        "char.pc.hero",
        "char.cara.green",
        SCOPE_SIDE,
        2,
    );
    seed_record(
        store,
        1,
        SCOPE_MAIN,
        "alia and bob share news at the main square",
    );
    seed_record(
        store,
        2,
        SCOPE_SIDE,
        "cara, dan and the PC meet at the side gate",
    );
}

/// The CONVERGENCE TWIN: the sweep-window row payloads a converged
/// [1,1] window commits (the materialization test pins them inline for
/// a fresh world). The boundary/failure tests below pin the SAME bytes
/// after a partial-set re-run and after a failed-sweep recovery — the
/// pure planners over the identical post-fold state derive identical
/// reports (source_count 4 = the four day-1 records; every belief
/// skip converged; the pc proposal RE-DERIVES every run).
fn converged_propagation_payload() -> Value {
    json!({
        "day_before": 1,
        "day_after": 1,
        "window": [1, 1],
        "propagation": { "appends": [], "evidence": [],
                         "hearer_count": 0, "source_count": 4 },
    })
}

fn converged_drift_payload() -> Value {
    json!({
        "day_before": 1,
        "day_after": 1,
        "window": [1, 1],
        "drift": { "appends": [], "drifted": 0,
                   "proposals": [
                       { "edge_id": "rel.edge.pc",
                         "reason": "player-adjacent: proposal + approval only" },
                   ],
                   "proposed": 1, "skipped": 2 },
    })
}

// --- §5 item 7 (boundary): a partial sweep row set re-runs and converges ----

/// Design §5 item 7's BOUNDARY half (the no-op half is pinned by
/// simulation_batch.rs `sweep_rerun_is_idempotent`): a window whose
/// sweep pass already holds a PARTIAL row set is NOT treated as
/// complete — the guard sees {1,2} ⇒ false ⇒ the sweep re-runs; the
/// stage upserts (INSERT OR REPLACE, the OQ-1 wiring) overwrite the
/// placeholder rows and insert steps 3/4 ⇒ the committed state
/// converges to the clean-run twin (rows 3/4 byte-identical to the
/// clean-run literals; rows 1/2 carry the real T6 content). The SECOND
/// run then hits the guard's true half: no-op success, zero model
/// calls, committed state byte-identical.
#[tokio::test]
async fn partial_sweep_rows_rerun_converges_to_clean_run() {
    let tmp = TempStore::new("t7-seam-2");
    let store = tmp.create();
    let jroot = TempRoot::new("t7-seam-2");
    let journal = journal_at(jroot.path());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_t7_world(&store);

    // The partial set: steps 1/2 under the sweep pass id, seeded at day
    // 0 — OUTSIDE window [1,1], so the day-range filter excludes them
    // from the T7 window preloads (the calling-pass exclusion is the
    // second belt). Their payloads are placeholders the sweep must
    // replace.
    for step in [1usize, 2] {
        chronicle::append(
            &store,
            &ChronicleRecord {
                pass_id: SWEEP_PASS_D1_D1.to_string(),
                step_seq: step,
                day: 0,
                scope: SCOPE_MAIN.to_string(),
                rtype: "scene.note".to_string(),
                payload: json!({ "text": "placeholder the sweep must overwrite" }),
                visibility: Visibility::Player,
                provenance: Provenance::Authored,
            },
        )
        .expect("seed placeholder sweep row");
    }

    let edges_before = raw_table_dump(tmp.path(), "edges");

    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client = client(transport.clone());
    // T9b: the first run PAUSES (the re-derived pc drift proposal is
    // player-facing ⇒ RequestApproval rides step 8 LAST) — the day
    // unit committed normally BEFORE the sweep (per-day barrier), but
    // the sweep's own rows ride the WORKING SET (the pause skipped
    // the commit barrier).
    skip_paused(&store, &client, &journal, &registry, 1, 1).await;
    assert_eq!(
        transport.requests().len(),
        1,
        "the uncommitted day 1 runs once"
    );
    assert_eq!(get_current_day(&store).expect("current day"), Some(1));

    // The DURABLE raw state still holds ONLY the seeded placeholders
    // {1,2}, untouched — the paused sweep committed nothing. The
    // working set (via the store handle below) carries the full
    // convergence set, with steps 3/4 byte-identical to the clean-run
    // literals (the convergence twin).
    assert_eq!(
        pass_row_ids(tmp.path(), SWEEP_PASS_D1_D1),
        vec![
            format!("{SWEEP_PASS_D1_D1}#1"),
            format!("{SWEEP_PASS_D1_D1}#2")
        ],
        "the paused sweep committed nothing durably"
    );
    let rows = all_rows(&store);
    let prop_row = rows
        .iter()
        .find(|r| r.rtype == "sim.bookkeeping_propagation")
        .expect("propagation sweep row");
    assert_eq!(prop_row.pass_id, SWEEP_PASS_D1_D1);
    assert_eq!(prop_row.step_seq, 3);
    assert_eq!(prop_row.payload, converged_propagation_payload());
    let drift_row = rows
        .iter()
        .find(|r| r.rtype == "sim.bookkeeping_drift")
        .expect("drift sweep row");
    assert_eq!(drift_row.pass_id, SWEEP_PASS_D1_D1);
    assert_eq!(drift_row.step_seq, 4);
    assert_eq!(drift_row.payload, converged_drift_payload());

    // The overwritten placeholders: steps 1/2 carry the real T6 rows
    // (Authored, day 1, the bookkeeping rtypes) — not `scene.note`.
    for (step, rtype) in [
        (1usize, "sim.bookkeeping_deadlines_clocks"),
        (2, "sim.bookkeeping_obligations"),
    ] {
        let row = rows
            .iter()
            .find(|r| r.pass_id == SWEEP_PASS_D1_D1 && r.step_seq == step)
            .expect("T6 sweep row");
        assert_eq!(row.rtype, rtype, "the placeholder was overwritten");
        assert_eq!(row.day, 1);
        assert_eq!(row.provenance, Provenance::Authored);
    }

    // Domain materialization identical to the clean run (the day fold
    // ran once; the re-run sweep added no domain rows).
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM beliefs"), 5);
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM belief_evidence"),
        5
    );
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM edge_evolution"),
        2
    );
    assert_eq!(
        raw_table_dump(tmp.path(), "edges"),
        edges_before,
        "OQ-T7-3: drift never touches the edges table"
    );

    // The second run: the guard now sees the complete set ⇒ no-op
    // success — zero model calls beyond the first run's single day-fold
    // call, committed state byte-identical.
    let committed = raw_table_dump(tmp.path(), "chronicle");
    let rerun = skip(&store, &client, &journal, &registry, 1, 1).await;
    assert!(rerun.days.is_empty(), "day 1 is committed: no day units");
    assert_eq!(
        transport.requests().len(),
        1,
        "the no-op re-run calls no model"
    );
    assert_eq!(
        raw_table_dump(tmp.path(), "chronicle"),
        committed,
        "the no-op re-run mutates nothing"
    );
}

// --- §5 item 5 (failure half): a failed sweep commits nothing ---------------

/// Design §5 item 5's FAILURE half (the success half is pinned by the
/// materialization test above), mirroring T6's failed-phase-no-commit
/// shape with its malformed-input injection: a window whose day 1 is
/// committed re-runs straight into the sweep; a dangling thread
/// deadline (created, linked, then hard-deleted — no FK on the
/// threads⇒events link) fails the sweep's driver-owned pre-reads with
/// the named `window_sweep` error BEFORE any stage runs ⇒ NO partial
/// appends persist (the raw-deleted sweep rows 3/4 stay deleted; the
/// domain tables, edges, and calendar are untouched; zero model calls).
/// Repairing the deadline (update_thread clears the group) makes the
/// SAME window converge to the clean-run twin on the next re-run.
#[tokio::test]
async fn failed_sweep_commits_nothing_and_recovers() {
    let tmp = TempStore::new("t7-seam-3");
    let store = tmp.create();
    let jroot = TempRoot::new("t7-seam-3");
    let journal = journal_at(jroot.path());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_t7_world(&store);

    let edges_before = raw_table_dump(tmp.path(), "edges");

    // A clean run first: the day fold materializes the T7 domain and
    // the sweep rides its eight rows into the WORKING SET (then pauses
    // — the pc drift proposal is player-facing; the pause skips the
    // commit barrier, so the DURABLE raw state holds no sweep rows).
    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client1 = client(transport);
    skip_paused(&store, &client1, &journal, &registry, 1, 1).await;
    assert_eq!(
        pass_row_ids(tmp.path(), SWEEP_PASS_D1_D1),
        Vec::<String>::new(),
        "the paused sweep committed nothing durably"
    );

    // Surgery: raw-delete the two T7 sweep rows (3/4) through the
    // store's own write channel and commit — the commit ABSORBS the
    // sweep's working set, so the durable set becomes the PARTIAL
    // {1,2,5,6,7,8} (the T7 pair 3/4 is gone — any incomplete set
    // trips the same guard path) and the raw read witnesses it (the
    // failed re-run must not restore them).
    for step in [3i64, 4] {
        store
            .query(
                "DELETE FROM chronicle WHERE id = ?",
                &[doltlite::Value::Text(format!("{SWEEP_PASS_D1_D1}#{step}"))],
            )
            .expect("raw delete of sweep rows");
    }
    store
        .commit("test: delete sweep rows 3/4")
        .expect("commit the surgery");
    assert_eq!(
        pass_row_ids(tmp.path(), SWEEP_PASS_D1_D1),
        vec![
            format!("{SWEEP_PASS_D1_D1}#1"),
            format!("{SWEEP_PASS_D1_D1}#2"),
            format!("{SWEEP_PASS_D1_D1}#5"),
            format!("{SWEEP_PASS_D1_D1}#6"),
            format!("{SWEEP_PASS_D1_D1}#7"),
            format!("{SWEEP_PASS_D1_D1}#8")
        ],
        "the surgery committed"
    );

    // The dangling deadline (simulation_batch.rs deleted_deadline_event
    // shape, verbatim): an event created, linked as a thread deadline,
    // then hard-deleted.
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
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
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
    let thread_id = EntityId::parse("thread.obligation.event-fair").expect("valid fixture id");
    let pred_cond =
        || ObjectiveCondition::Pred(EntityId::parse("pred.check.anything").expect("valid id"));
    create_thread(
        &store,
        &thread_id,
        &ThreadStatus::Open,
        &[pred_cond()],
        &baker,
        &[],
        1,
        Some(ThreadDeadline::Event(doomed_event.event_id.clone())),
        Visibility::Player,
    )
    .expect("create thread");
    delete_event(
        &store,
        &doomed_event.event_id,
        "test: the deadline event is deleted",
    )
    .expect("delete the deadline event");

    // The re-run: day 1 is committed ⇒ zero day units ⇒ straight into
    // the sweep, whose driver-owned pre-reads fail on the dangling
    // deadline BEFORE any stage runs. DIRECT driver call (the `skip`
    // helper expects success) — pin the exact named error.
    let transport2 = Arc::new(FakeTransport::new(vec![]));
    let client2 = client(transport2.clone());
    let err = run_skip_window(
        &store,
        &client2,
        &journal,
        &registry,
        1,
        1,
        CONFIG_NAME,
        &pc(),
        RULES,
        PC_STATE,
    )
    .await
    .expect_err("the dangling deadline fails the sweep");
    assert_eq!(
        err.to_string(),
        "stage window_sweep failed: deadline status: thread `thread.obligation.event-fair` links unknown deadline event `event.main.fair-day`",
        "the exact named error"
    );
    assert!(
        matches!(
            &err,
            PipelineError::StageFailed(FlowError::StageFailed {
                step: "window_sweep",
                ..
            })
        ),
        "the failure carries the window_sweep step: {err:?}"
    );
    assert_eq!(
        transport2.requests().len(),
        0,
        "the failure precedes any model call"
    );

    // NO partial appends persist: the surgery's absence is untouched
    // (the committed set is still the partial {1,2,5,6,7,8} — the T7
    // pair 3/4 stays deleted), the domain tables are exactly as the
    // clean run left them, and the calendar never moved.
    assert_eq!(
        pass_row_ids(tmp.path(), SWEEP_PASS_D1_D1),
        vec![
            format!("{SWEEP_PASS_D1_D1}#1"),
            format!("{SWEEP_PASS_D1_D1}#2"),
            format!("{SWEEP_PASS_D1_D1}#5"),
            format!("{SWEEP_PASS_D1_D1}#6"),
            format!("{SWEEP_PASS_D1_D1}#7"),
            format!("{SWEEP_PASS_D1_D1}#8")
        ],
        "the failed sweep committed nothing"
    );
    assert_eq!(raw_count(tmp.path(), "SELECT COUNT(*) FROM beliefs"), 5);
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM belief_evidence"),
        5
    );
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM edge_evolution"),
        2
    );
    assert_eq!(
        raw_table_dump(tmp.path(), "edges"),
        edges_before,
        "the failed sweep never reaches the drift stage"
    );
    assert_eq!(get_current_day(&store).expect("current day"), Some(1));

    // Recovery: clear the dangling deadline (update_thread's Some(None)
    // clears the deadline group) and re-run the SAME window — the
    // guard sees the PARTIAL set ⇒ the FULL sweep re-runs ⇒ rows 3/4
    // re-materialize in the WORKING SET and the set converges to the
    // clean-run twin — but the re-run pauses again on the player-facing
    // pc proposal, so the DURABLE raw state stays the surgery's partial
    // set (the pause skipped the barrier). Still zero model calls and
    // no calendar movement.
    update_thread(&store, &thread_id, None, None, None, Some(None), None)
        .expect("clear the dangling deadline");
    skip_paused(&store, &client2, &journal, &registry, 1, 1).await;
    assert_eq!(get_current_day(&store).expect("current day"), Some(1));
    assert_eq!(
        transport2.requests().len(),
        0,
        "the recovery run calls no model"
    );
    assert_eq!(
        pass_row_ids(tmp.path(), SWEEP_PASS_D1_D1),
        vec![
            format!("{SWEEP_PASS_D1_D1}#1"),
            format!("{SWEEP_PASS_D1_D1}#2"),
            format!("{SWEEP_PASS_D1_D1}#5"),
            format!("{SWEEP_PASS_D1_D1}#6"),
            format!("{SWEEP_PASS_D1_D1}#7"),
            format!("{SWEEP_PASS_D1_D1}#8")
        ],
        "the recovery run pauses before the barrier: the durable set \
         stays the surgery's partial set"
    );
    let rows = all_rows(&store);
    let mut sweep_steps: Vec<usize> = rows
        .iter()
        .filter(|r| r.pass_id == SWEEP_PASS_D1_D1)
        .map(|r| r.step_seq)
        .collect();
    sweep_steps.sort_unstable();
    assert_eq!(
        sweep_steps,
        (1..=8usize).collect::<Vec<_>>(),
        "the working set re-materialized the full eight-row set"
    );
    let prop_row = rows
        .iter()
        .find(|r| r.rtype == "sim.bookkeeping_propagation")
        .expect("propagation sweep row");
    assert_eq!(prop_row.payload, converged_propagation_payload());
    let drift_row = rows
        .iter()
        .find(|r| r.rtype == "sim.bookkeeping_drift")
        .expect("drift sweep row");
    assert_eq!(drift_row.payload, converged_drift_payload());
}
