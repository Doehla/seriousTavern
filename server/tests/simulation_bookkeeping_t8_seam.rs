//! Task 0010-T8 seam suite (§4 of the T8 design brief): the T8
//! bookkeeping trio materialized through the REAL drivers — the
//! day-unit fold's additive `bookkeeping` keys (`resource_drift` /
//! `plot_review` / `consistency`, window `[day_after, day_after]`)
//! and the window sweep's steps 5/6/7 rows under the window-scoped
//! pass id — plus the two seam invariants T8 owns:
//!
//! * B1 — the T8 stages write ZERO domain rows (the seven domain
//!   tables are byte-identical across a run whose reports are
//!   non-trivial), and
//! * the sweep re-run guard — a committed window re-runs as a no-op
//!   success (the 8-row completeness set, T8 extension).
//!
//! The B2 byte-identity claim is pinned END-TO-END here: for a
//! single-day window the fold and the sweep stages 5/6/7 plan the
//! SAME reports over the SAME window bounds — the serialized JSON is
//! identical (the shared-`plan_t8_fold` rationale, verified through
//! the real drivers rather than at the planner level).
//!
//! Observation surface: the t7_seam template — raw engine reads of
//! COMMITTED state (`pass_row_ids` / `raw_table_dump`) PLUS the
//! store-handle working-set witness (`all_rows`). T9b PAUSE SEMANTICS
//! DIVERGE BY WORLD (flagged in the seam report): THIS t8 world's day
//! fold emits ZERO domain writes, so no SQL transaction is left open
//! on the connection and the wiring upsert path AUTOCOMMITS the
//! sweep's eight rows into the shared working set — a raw fresh-
//! connection read SEES them (pinned below). The t7 world's day fold
//! emits belief/drift inserts that leave an open transaction absorbing
//! the pre-pause rows (invisible to raw reads — t7_seam pins that
//! case). See batch.rs's Paused-arm comment (T9b §3b correction).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::arcs::{ArcStatus, LinkedEventRef, create_arc};
use serious_tavern::calendar::{Date, init_play_state};
use serious_tavern::characters::{Provenance as CharacterProvenance, create_character};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter, Visibility};
use serious_tavern::flow::{FlowError, Journal};
use serious_tavern::ids::EntityId;
use serious_tavern::items::{Provenance as ItemProvenance, create_catalog_item, create_owned_item};
use serious_tavern::llm::{
    EnvFn, FakeTransport, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::orgs::{
    CohesionInputs, OrgStructure, Provenance as OrgProvenance, StockItem, create_org,
};
use serious_tavern::pipeline::PipelineError;
use serious_tavern::simulation::{run_skip_window, tick_pass_id};
use serious_tavern::store::{EventRecord, Store, create_event};

// --- temp store / journal root (t7_seam template) ---------------------------

/// Test-scoped temp DoltLite store: unique per test (pid + label +
/// counter), removed on drop.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-simt8seam-{}-{}-{}.doltlite",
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
            "st-simt8seam-journal-{}-{}-{}",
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

// --- driver fixtures (t7_seam templates, verbatim shapes) --------------------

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
/// site stays a one-liner. The 8 sweep rows RIDE THE WORKING SET and
/// the pause skips the commit barrier (batch.rs :1696-1707). Unlike
/// the t7 world, THIS world's day fold emits zero domain writes, so
/// no transaction is open on the connection and the wiring upsert
/// path AUTOCOMMITS them into the shared working set: they are
/// visible BOTH via the store handle (`all_rows`) AND to a raw
/// fresh-connection read (`pass_row_ids`) — pinned at each call site.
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

// --- observation helpers (t7_seam templates) ---------------------------------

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

fn eid(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("grammar-valid fixture id")
}

// --- T8 world fixtures --------------------------------------------------------

/// The scope instance every event/fixture anchors to.
const SCOPE_MAIN: &str = "scope.town.main";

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

/// Declare the shared scope kind + the fixture instance (kind BEFORE
/// instance — the t7_seam scope fixture pattern).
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

/// The B5 death token (pinned convention, OQ-T8-4): `status_flags`
/// contains the exact string "dead" — `create_character` has no
/// status_flags param, so the death fixture is a raw UPDATE (the
/// characters DDL stores the column as a JSON array of strings). The
/// B6 location join needs `location` set to an event's scope anchor.
fn mark_dead_at(store: &Store, id: &str, location: &str) {
    use doltlite::Value as DbValue;
    store
        .query(
            "UPDATE characters SET status_flags = ?, location = ? WHERE id = ?",
            &[
                DbValue::Text(json!(["dead"]).to_string()),
                DbValue::Text(location.to_string()),
                DbValue::Text(id.to_string()),
            ],
        )
        .expect("raw character update");
}

/// One authored event (the events.rs fixture shape): agreed, no
/// window bounds, no prereqs — scheduled on `day`, anchored to
/// `scope`.
fn seed_event(store: &Store, id: &str, day: i64, scope: &str) {
    create_event(
        store,
        &EventRecord {
            event_id: eid(id),
            scope_anchor: eid(scope),
            scheduled_date: Date::try_from_day_number(day).expect("valid day number"),
            window_start: None,
            window_end: None,
            player_agreed: true,
            undecided: false,
            world_event: false,
            visibility: Visibility::Gm,
            prereqs: Vec::new(),
            resource_reqs: Vec::new(),
        },
    )
    .expect("seed event");
}

/// The catalog side of the pinned rule table: category "food" keys the
/// `food` rule (−1/day, consumption); resclass stays None (the
/// category fallback path — the resclass grammar is code-owned, B2).
fn seed_catalog_ration(store: &Store) {
    create_catalog_item(
        store,
        &eid("item.catalog.ration"),
        ItemProvenance::Campaign,
        "Ration",
        "A travel ration.",
        "food",
        None,
        &json!({}),
    )
    .expect("seed catalog item");
}

/// The owned-inventory side: 5 rations owned by the PC at the main
/// scope (the drift item's location anchor).
fn seed_owned_ration(store: &Store) {
    create_owned_item(
        store,
        &eid("item.owned.ration"),
        &eid("item.catalog.ration"),
        5,
        &eid("char.pc.hero"),
        Some(&eid(SCOPE_MAIN)),
    )
    .expect("seed owned item");
}

/// The org-stock side: one faction org stocking 10 rations (the
/// `org_stock` origin of the drift report).
fn seed_org_granary(store: &Store) {
    create_org(
        store,
        &eid("org.faction.granary"),
        "faction",
        OrgProvenance::Campaign,
        None,
        "Granary",
        "Stores the district's food.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs {
            stock: vec![StockItem {
                item_ref: eid("item.catalog.ration"),
                qty: 10,
            }],
            ..CohesionInputs::default()
        },
        "cohesive",
    )
    .expect("seed org");
}

/// The plot side: one Active arc linked to `event.scene.meeting` with
/// the PC as participant (window-relevant via the event link ⇒ arc
/// rule 5's advance proposal), one Active arc with NO links and a
/// non-PC participant (no window activity ⇒ stall flag).
fn seed_arcs(store: &Store) {
    create_arc(
        store,
        &eid("arc.plot.meeting"),
        &ArcStatus::Active,
        &[eid("char.pc.hero")],
        &[eid("char.pc.hero")],
        &[LinkedEventRef::Event(eid("event.scene.meeting"))],
        None,
        None,
        Visibility::Gm,
    )
    .expect("seed meeting arc");
    create_arc(
        store,
        &eid("arc.plot.stalled"),
        &ArcStatus::Active,
        &[eid("char.npc.seed")],
        &[eid("char.npc.seed")],
        &[],
        None,
        None,
        Visibility::Gm,
    )
    .expect("seed stalled arc");
}

/// The full T8 world: scope + three characters (one dead at the main
/// scope) + the food catalog/owned/org-stock triangle + two day-1
/// events sharing the scope anchor (the narrow date-scope conflict
/// trigger) + the two plot arcs.
fn seed_t8_world(store: &Store) {
    seed_scope_kind(store);
    seed_scope_instance(store, SCOPE_MAIN);
    for c in ["char.pc.hero", "char.npc.seed", "char.corpse.one"] {
        seed_char(store, c);
    }
    mark_dead_at(store, "char.corpse.one", SCOPE_MAIN);
    seed_catalog_ration(store);
    seed_owned_ration(store);
    seed_org_granary(store);
    seed_event(store, "event.scene.meeting", 1, SCOPE_MAIN);
    seed_event(store, "event.scene.rival", 1, SCOPE_MAIN);
    seed_arcs(store);
}

// --- expected report shapes (the pinned wire pins) ----------------------------

/// One drift item's expected JSON (serde-tagged origin, snake_case).
fn drift_item(origin: Value, qty: i64, days: i64, scope_ref: Option<&str>) -> Value {
    json!({
        "origin": origin,
        "catalog_ref": "item.catalog.ration",
        "resclass_ref": null,
        "rule_class": "consumption",
        "per_day_delta": -1,
        "days_in_window": days,
        "projected_delta": -days,
        "projected_qty": qty - days,
        "scope_ref": scope_ref,
    })
}

/// The expected resource-drift report over `days` window days: the
/// owned ration (PC-scoped) first, then the org stock (origin ids
/// sort `item.*` < `org.*`); both key the `food` rule (−1/day).
fn expected_resource_drift(days: i64) -> Value {
    json!({
        "items": [
            drift_item(
                json!({
                    "origin": "owned",
                    "owned_id": "item.owned.ration",
                    "owner_id": "char.pc.hero"
                }),
                5,
                days,
                Some("scope.town.main"),
            ),
            drift_item(
                json!({ "origin": "org_stock", "org_id": "org.faction.granary" }),
                10,
                days,
                None,
            ),
        ],
        "drift_count": 2,
        "none_count": 0,
    })
}

/// The expected plot-review report: the meeting arc advances (its
/// linked event is scheduled within the window), the stalled arc
/// flags (no window activity); sorted by subject id.
fn expected_plot_review() -> Value {
    json!({
        "assessments": [
            {
                "subject_kind": "arc",
                "subject_id": "arc.plot.meeting",
                "kind": "advance_proposal",
                "player_adjacent": true,
                "evidence": [],
            },
            {
                "subject_kind": "arc",
                "subject_id": "arc.plot.stalled",
                "kind": "stall_flag",
                "player_adjacent": false,
                "evidence": [],
            },
        ],
        "advance_count": 1,
        "stall_count": 1,
        "wake_count": 0,
        "pred_blocked_count": 0,
    })
}

/// The expected consistency report: the narrow date-scope conflict
/// (two day-1 events on one anchor) FIRST (kind token
/// `date_scope_conflict` < `dead_npc_at_event`), then the two
/// dead-NPC location-join flags (the corpse sits at both events'
/// anchor), sorted by (kind token, subjects).
fn expected_consistency() -> Value {
    json!({
        "flags": [
            {
                "kind": "date_scope_conflict",
                "subjects": ["event.scene.meeting", "event.scene.rival"],
                "evidence": ["1"],
                "message": "conflicting events on one date",
            },
            {
                "kind": "dead_npc_at_event",
                "subjects": ["char.corpse.one", "event.scene.meeting"],
                "evidence": ["location_join"],
                "message": "dead character at event",
            },
            {
                "kind": "dead_npc_at_event",
                "subjects": ["char.corpse.one", "event.scene.rival"],
                "evidence": ["location_join"],
                "message": "dead character at event",
            },
        ],
        "dead_npc_count": 2,
        "dangling_count": 0,
        "conflict_count": 1,
    })
}

/// One sweep row's expected payload: the window bounds + the report
/// under its pinned key.
fn sweep_payload(day_before: i64, day_after: i64, key: &str, report: Value) -> Value {
    let mut value = json!({
        "day_before": day_before,
        "day_after": day_after,
        "window": [day_before, day_after],
    });
    value[key] = report;
    value
}

// --- §4.2/§4.3: the fold keys + sweep rows 5/6/7 materialize ------------------

#[tokio::test]
async fn fold_and_sweep_materialize_t8_reports() {
    let tmp = TempStore::new("t8-seam-1");
    let store = tmp.create();
    let jroot = TempRoot::new("t8-seam-1");
    let journal = journal_at(jroot.path());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_t8_world(&store);

    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client = client(transport);
    // T9b: the t8 world yields player-facing pending items ⇒ the
    // sweep's step 8 rides RequestApproval LAST ⇒ the run PAUSES (the
    // named error is pinned by the helper); the day fold committed
    // normally BEFORE the pause, so the day-row pins below read the
    // committed state while the sweep-row pins read the WORKING SET.
    skip_paused(&store, &client, &journal, &registry, 1, 1).await;

    // The day fold (step-2 row): the EXISTING `bookkeeping` key grows
    // the three T8 keys (additive — the T6/T7 keys survive alongside).
    let pass_id = tick_pass_id(1).expect("tick pass id");
    let rows = all_rows(&store);
    let day_start = rows
        .iter()
        .find(|r| r.rtype == "sim.day_start")
        .expect("collect row");
    assert_eq!(day_start.pass_id, pass_id);
    assert_eq!(day_start.step_seq, 2, "the collect row is step 2");
    let bk = &day_start.payload["bookkeeping"];
    assert!(bk.get("deadlines_clocks").is_some(), "T6 keys survive");
    assert!(bk.get("obligations").is_some(), "T6 keys survive");
    assert!(bk.get("propagation").is_some(), "T7 keys survive");
    assert!(bk.get("drift").is_some(), "T7 keys survive");
    // The fold window is the single simulated day [1,1]: zero-day
    // projections (honest — `days_in_window = day_after - day_before`).
    assert_eq!(
        bk["resource_drift"],
        expected_resource_drift(0),
        "the fold's resource-drift report over window [1,1]"
    );
    assert_eq!(
        bk["plot_review"],
        expected_plot_review(),
        "the fold's plot-review report"
    );
    assert_eq!(
        bk["consistency"],
        expected_consistency(),
        "the fold's consistency report"
    );

    // The sweep window [1,1]: EIGHT rows under the window-scoped pass
    // id (T6 steps 1/2 + T7 steps 3/4 + T8 steps 5/6/7 + T9 step 8 —
    // the guard's completeness set). T9b PAUSE SEMANTICS, t8 WORLD:
    // the trailing RequestApproval pauses the sweep BEFORE the commit
    // barrier, and the eight rows ride the WORKING SET — BUT unlike
    // the t7 world they are ALSO visible to the raw fresh-connection
    // read: this world's day fold emits zero domain writes (no seed
    // chronicle records ⇒ no propagation appends; no edges ⇒ no
    // drift appends), so no SQL transaction is left open on the
    // connection and the wiring upsert path AUTOCOMMITS each row
    // into the shared working set (batch.rs Paused-arm comment,
    // T9b §3b). The t7 world's day-fold inserts leave an open
    // transaction that absorbs the pre-pause rows (t7_seam pins that
    // case) — the divergence is world-data dependent (flagged).
    let sweep_pass = "sim_sweep_d1_d1";
    let expected_sweep_rows = (1..=8)
        .map(|step| format!("{sweep_pass}#{step}"))
        .collect::<Vec<_>>();
    assert_eq!(
        pass_row_ids(tmp.path(), sweep_pass),
        expected_sweep_rows,
        "the pre-pause upserts autocommit into the shared working set: \
         a raw read SEES all eight rows (no absorbing txn in this world)"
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
    let t8_rows = [
        (
            5,
            "sim.bookkeeping_resource_drift",
            "resource_drift",
            expected_resource_drift(0),
        ),
        (
            6,
            "sim.bookkeeping_plot_review",
            "plot_review",
            expected_plot_review(),
        ),
        (
            7,
            "sim.bookkeeping_consistency",
            "consistency",
            expected_consistency(),
        ),
    ];
    for (step, rtype, key, report) in t8_rows {
        let row = rows
            .iter()
            .find(|r| r.rtype == rtype)
            .unwrap_or_else(|| panic!("the {rtype} sweep row"));
        assert_eq!(row.pass_id, sweep_pass, "{rtype} rides the sweep pass");
        assert_eq!(row.step_seq, step, "{rtype} is sweep step {step}");
        assert_eq!(row.day, 1, "the sweep row day = the window end");
        assert_eq!(row.provenance, Provenance::Simulated, "{rtype} provenance");
        assert_eq!(row.visibility, Visibility::Gm, "{rtype} visibility");
        assert_eq!(
            row.payload,
            sweep_payload(1, 1, key, report),
            "{rtype} payload"
        );
    }

    // B2 END-TO-END: for a single-day window the fold and the sweep
    // stages plan the SAME reports over the SAME bounds — byte-identical
    // serialized JSON (the shared-`plan_t8_fold` rationale; both sides
    // use `days_in_window = day_after - day_before`, so even the drift
    // projections agree — zero for a one-day window).
    let drift_row = rows
        .iter()
        .find(|r| r.rtype == "sim.bookkeeping_resource_drift")
        .expect("drift row");
    assert_eq!(
        drift_row.payload["resource_drift"]["items"][0]["days_in_window"],
        json!(0),
        "a one-day window projects zero days (span arithmetic)"
    );
    assert_eq!(
        bk["resource_drift"], drift_row.payload["resource_drift"],
        "fold == sweep byte-identity (resource drift)"
    );
    assert_eq!(
        bk["plot_review"],
        rows.iter()
            .find(|r| r.rtype == "sim.bookkeeping_plot_review")
            .expect("plot row")
            .payload["plot_review"],
        "fold == sweep byte-identity (plot review)"
    );
    assert_eq!(
        bk["consistency"],
        rows.iter()
            .find(|r| r.rtype == "sim.bookkeeping_consistency")
            .expect("consistency row")
            .payload["consistency"],
        "fold == sweep byte-identity (consistency)"
    );
}

// --- B1: the T8 stages write ZERO domain rows ---------------------------------

#[tokio::test]
async fn t8_stages_write_zero_domain_rows() {
    let tmp = TempStore::new("t8-seam-b1");
    let store = tmp.create();
    let jroot = TempRoot::new("t8-seam-b1");
    let journal = journal_at(jroot.path());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_t8_world(&store);

    // The seven domain tables the T8 stages must never touch (the
    // reports ARE the output — adjustments are GM-disposed via T9).
    const DOMAIN_TABLES: [&str; 7] = [
        "item_owned",
        "item_catalog",
        "orgs",
        "arcs",
        "threads",
        "events",
        "characters",
    ];
    let before: Vec<(String, String)> = DOMAIN_TABLES
        .iter()
        .map(|t| (t.to_string(), raw_table_dump(tmp.path(), t)))
        .collect();

    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client = client(transport);
    // T9b: the run PAUSES at the sweep's trailing RequestApproval (the
    // named error is pinned by the helper) — the pause skips the commit
    // barrier, so the RAW dumps below witness the committed surface
    // (the day fold's writes, if any landed in these tables, plus the
    // untouched seed). The helper's pinned pause ALSO witnesses the
    // run happened: the sweep reached its step 8 on the working set.
    skip_paused(&store, &client, &journal, &registry, 1, 1).await;

    // The run's reports are NON-TRIVIAL (seed_t8_world pins drift,
    // plot, and consistency content) — yet every domain table is
    // byte-identical: the stages wrote nothing but chronicle rows.
    for (table, dump) in before {
        let after = raw_table_dump(tmp.path(), &table);
        assert_eq!(
            after, dump,
            "B1: the {table} table is byte-identical across the run"
        );
    }
}

// --- the sweep re-run guard: a committed window is a no-op success ------------

#[tokio::test]
async fn committed_window_reruns_as_noop() {
    let tmp = TempStore::new("t8-seam-guard");
    let store = tmp.create();
    let jroot = TempRoot::new("t8-seam-guard");
    let journal = journal_at(jroot.path());
    let registry = registry();
    init_play_state(&store, 0).expect("init play state");
    seed_t8_world(&store);

    let transport = Arc::new(FakeTransport::new(vec![response(1)]));
    let client = client(transport);
    // T9b: the first run PAUSES (player-facing pending items ⇒
    // RequestApproval rides step 8 LAST — the named error is pinned by
    // the helper). The day unit committed normally BEFORE the sweep
    // (per-day barrier), but the sweep's eight rows ride the WORKING
    // SET (the pause skipped the commit barrier).
    skip_paused(&store, &client, &journal, &registry, 1, 1).await;

    // Pin the RAW state after the pause: the chronicle dump holds the
    // committed day rows PLUS the eight sweep rows — this world's day
    // fold emits zero domain writes, so no transaction is open on the
    // connection and the wiring upsert path AUTOCOMMITS the pre-pause
    // rows into the shared working set (a raw read sees them; the t7
    // world's open transaction absorbs them — t7_seam pins that case).
    // The barrier still never ran: no dolt versioning commit.
    let chronicle_before = raw_table_dump(tmp.path(), "chronicle");
    let sweep_rows = pass_row_ids(tmp.path(), "sim_sweep_d1_d1");
    assert_eq!(
        sweep_rows,
        (1..=8)
            .map(|step| format!("sim_sweep_d1_d1#{step}"))
            .collect::<Vec<_>>(),
        "the pre-pause upserts autocommit into the shared working set"
    );

    // Re-run the SAME window: the resume anchor sees the committed
    // day ⇒ zero day units (no LLM calls — the transport is spent),
    // and the re-run guard (sweep_rows_committed, T8 extension) reads
    // via the STORE HANDLE ⇒ it sees the WORKING SET's complete
    // eight-row set ⇒ a no-op SUCCESS, not an error and not a
    // duplicate write.
    let rerun = skip(&store, &client, &journal, &registry, 1, 1).await;
    assert!(rerun.days.is_empty(), "day 1 is committed: no day units");

    assert_eq!(
        raw_table_dump(tmp.path(), "chronicle"),
        chronicle_before,
        "the re-run writes nothing: the chronicle is byte-identical"
    );
    assert_eq!(
        pass_row_ids(tmp.path(), "sim_sweep_d1_d1"),
        sweep_rows,
        "the re-run adds no sweep rows"
    );
}
