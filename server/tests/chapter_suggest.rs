//! T11 session-4b acceptance suite: the close-suggestion driver
//! (chapters/suggest.rs, A2 + T9 notify-not-gate precedent) — the NEW
//! acceptance-matrix pins the brief's §4b list adds on top of the 4a
//! suite (chapter_close.rs):
//!
//! 1. arc-resolved E2E: the mutator resolves an arc ⇒ detection fires
//!    ⇒ the suggestion row is pinned field-by-field ⇒ the chapter is
//!    STILL OPEN (a suggestion never closes).
//! 2. thread-cluster N=2 boundary (D3): 2 in-window completions ⇒
//!    ONE cluster candidate; exactly 1 ⇒ nothing.
//! 3. term-end: a festival inside the window ⇒ candidate (D2 default
//!    policy); a degenerate no-festival calendar ⇒ nothing.
//! 4. P3: the full close_chapter_pipeline run leaves every live-state
//!    table (edges §4.2, org cohesion §4.3, inventories §4.4, beliefs
//!    §5.3, reputation §5.4) BYTE-IDENTICAL (raw committed-state
//!    dumps, T6 no-mutation precedent; summaries/save_refs excluded —
//!    the close pipeline owns those surfaces).
//! 5. suggestion determinism: two independent stores + identical
//!    inputs ⇒ byte-identical rows (no wall clock, D4).
//! 6. approval-confirmed close wiring: a fired suggestion ⇒ the
//!    approval reason is Some ⇒ re-entering close_chapter_pipeline
//!    (the confirmed close) closes the chapter (4a fixtures reused).
//!
//! Deterministic (D4): fixed day numbers, temp stores, canned LLM
//! responses — never wall clock.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::arcs::{ArcStatus, apply_arc_status, create_arc, get_arc};
use serious_tavern::beliefs::{BeliefStance, BeliefSubject, create_belief};
use serious_tavern::calendar::{CalendarStructure, EpochDecl, FestivalDecl, MonthDecl};
use serious_tavern::chapters::{
    ArcSnapshot, CloseSuggestionInput, DayWindow, SeamTrigger, ThreadSnapshot,
    close_chapter_pipeline, detect_close_suggestions, get_chapter, open_chapter,
};
use serious_tavern::characters::{Provenance as CharProvenance, create_character};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter};
use serious_tavern::compaction::CompactionContext;
use serious_tavern::edges::create_edge;
use serious_tavern::ids::EntityId;
use serious_tavern::items::{Provenance as ItemProvenance, create_catalog_item, create_owned_item};
use serious_tavern::llm::{
    EnvFn, FakeTransport, GenParams, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::orgs::{CohesionInputs, OrgStructure, Provenance as OrgProvenance, create_org};
use serious_tavern::reputation::create_rep;
use serious_tavern::store::{Store, StoreWrite, WriteOp};
use serious_tavern::threads::{
    ObjectiveCondition, ThreadStatus, apply_thread_status, create_thread, get_thread,
};
use serious_tavern::visibility::Visibility;

// --- fixtures (chapter_close.rs verbatim — the 4a suite's surfaces) ----------------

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
            "st-chapter-suggest-{}-{}-{}.doltlite",
            std::process::id(),
            n,
            label
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn create(&self) -> Store {
        Store::create(self.path()).expect("Store::create")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid id")
}

/// All chronicle rows with scope `chapter` + the given rtype (the
/// lifecycle-event query — deterministic order from `chronicle::query`;
/// chapter_close.rs `chapter_events` precedent).
fn chapter_events(store: &Store, rtype: &str) -> Vec<ChronicleRecord> {
    chronicle::query(
        store,
        &RecordFilter {
            scope: Some("chapter".to_string()),
            rtype: Some(rtype.to_string()),
            ..Default::default()
        },
        None,
    )
    .expect("query chronicle")
}

// --- LLM fixtures (chapter_close.rs / chapter_distill.rs verbatim) ----------------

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

fn prof(base: &str, model: &str) -> Profile {
    Profile {
        base_url: base.to_string(),
        model: model.to_string(),
        format: WireFormat::Chat,
        api_key_env: None,
        source: None,
        fallback: Vec::new(),
        params: Some(GenParams {
            temperature: Some(0.5),
            max_tokens: Some(100),
            top_p: None,
            stop: None,
        }),
    }
}

/// Client wired to a canned-response transport, summarization role
/// mapped (the close pipeline's distill role).
fn sum_client(responses: Vec<Value>) -> (LlmClient, Arc<FakeTransport>) {
    let transport = Arc::new(FakeTransport::new(responses));
    let mut config = LlmConfig::default();
    config
        .profiles
        .insert("s".to_string(), prof("http://x/v1", "sum"));
    config.roles.insert(Role::Summarization, "s".to_string());
    let handle: Arc<FakeTransport> = Arc::clone(&transport);
    let client = LlmClient::with_env(
        env_from(&[]),
        Arc::new(Registry::new(config).expect("reg")),
        handle,
    );
    (client, transport)
}

/// Canned chat-completions response carrying `content` (parse_chat shape).
fn digest(content: &str) -> Value {
    json!({"choices": [{"message": {"content": content}}]})
}

// --- domain fixtures (mutators.rs verbatim — the real gate chain) ------------------

/// Seed one live character (arcs.rs fixture verbatim — liveness for
/// stake/giver gates).
fn seed_char(store: &Store, raw: &str) {
    create_character(
        store,
        &id(raw),
        "npc",
        CharProvenance::Campaign,
        None,
        "Fixture NPC",
        &json!({}),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
}

/// A grammar-valid `pred` objective condition (threads.rs fixture
/// verbatim): the default objective for thread fixtures.
fn pred_cond() -> ObjectiveCondition {
    ObjectiveCondition::Pred(id("pred.check.anything"))
}

/// Create one arc fixture through the real gate chain (live char
/// stake, no participants/links/anchor).
fn make_arc(store: &Store, arc_id: &str, status: ArcStatus) {
    create_arc(
        store,
        &id(arc_id),
        &status,
        &[id("char.npc.alia")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("create arc fixture");
}

/// Create one thread fixture through the real gate chain (live char
/// giver, Open status).
fn make_thread(store: &Store, thread_id: &str) {
    create_thread(
        store,
        &id(thread_id),
        &ThreadStatus::Open,
        &[pred_cond()],
        &id("char.npc.alia"),
        &[],
        3,
        None,
        Visibility::Player,
    )
    .expect("create thread fixture");
}

/// The caller's snapshot mapping (the driver's injected-input contract):
/// read the REAL arc row back and map it onto an [`ArcSnapshot`] —
/// E2E pins go through the mutator first, so the snapshot reflects the
/// mutator-written status column.
fn arc_snapshot(store: &Store, raw: &str) -> ArcSnapshot {
    let arc = get_arc(store, &id(raw), None)
        .expect("get arc")
        .expect("arc row exists");
    ArcSnapshot {
        arc_id: arc.id,
        status: arc.status,
    }
}

/// The thread-side snapshot mapping (same contract as [`arc_snapshot`]).
fn thread_snapshot(store: &Store, raw: &str) -> ThreadSnapshot {
    let thread = get_thread(store, &id(raw), None)
        .expect("get thread")
        .expect("thread row exists");
    ThreadSnapshot {
        thread_id: thread.id,
        status: thread.status,
    }
}

/// The open-chapter day window `[open_day, current_day]` (the seams
/// window contract — `close_day` is NULL while open).
fn window(from: i64, to: i64) -> DayWindow {
    DayWindow { from, to }
}

// --- calendar fixtures (tests/seams.rs synthetic verbatim) ------------------------

/// A synthetic 2×10 calendar (year length 20) with three festivals:
/// NewYear (1,1), Midyear (1,5), Harvest (2,8). The last festival of
/// the year is Harvest at position (2,8) — year-1 absolute day 17 —
/// so the D2 default convention yields term-end days 17, 37, 57, …
fn synthetic() -> CalendarStructure {
    CalendarStructure {
        name: "Synthetic 2x10".to_string(),
        epochs: vec![EpochDecl {
            name: "Era".to_string(),
            start_day: 0,
        }],
        week_length: 1,
        week_names: vec!["d".to_string()],
        months: vec![
            MonthDecl {
                name: "M1".to_string(),
                length: 10,
            },
            MonthDecl {
                name: "M2".to_string(),
                length: 10,
            },
        ],
        day_label: "day".to_string(),
        festivals: vec![
            FestivalDecl {
                name: "NewYear".to_string(),
                month: 1,
                day: 1,
            },
            FestivalDecl {
                name: "Midyear".to_string(),
                month: 1,
                day: 5,
            },
            FestivalDecl {
                name: "Harvest".to_string(),
                month: 2,
                day: 8,
            },
        ],
    }
}

/// The DEGENERATE calendar (the seams fixture's no-festival shape):
/// same structure, zero festivals — the D2 default yields nothing, so
/// term-end never fires (the acceptance-matrix negative pin).
fn no_festivals() -> CalendarStructure {
    let mut structure = synthetic();
    structure.festivals.clear();
    structure
}

// --- P3 fixtures (simulation_batch.rs T6 no-mutation precedent) -------------------

/// Raw dump of one table through a raw engine connection (committed
/// state only — the `raw_count` precedent): every row serialized as
/// `columns|values` (Debug-rendered), sorted for determinism. The
/// byte-identity pin surface: comparable across a run.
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

/// Seed one row in EVERY protected live-state domain (items, beliefs,
/// rep, orgs, edges) so the P3 byte-identity pin below is
/// NON-VACUOUS: each domain table holds a real row before the run
/// (simulation_batch.rs `seed_domain_rows` verbatim — requires the
/// baker character liveness fixture).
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
    // The rep faction must be a LIVE `org` (reputation/dal.rs
    // gate_faction refuses a non-org / non-live faction), so seed one
    // first.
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

// --- pin 1: arc-resolved E2E ⇒ suggestion row, chapter STILL OPEN ------------------

#[test]
fn arc_resolved_end_to_end_suggests_and_leaves_chapter_open() {
    let ts = TempStore::new("arc-e2e");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open chapter");

    // E2E: the MUTATOR resolves the arc (row flip + ONE `arc.status`
    // event in ONE txn) — the in-window event is the seam's proof.
    make_arc(&store, "arc.story.first", ArcStatus::Proposed);
    apply_arc_status(
        &store,
        &id("arc.story.first"),
        &ArcStatus::Resolved,
        20,
        "parm",
        0,
    )
    .expect("resolve arc");

    // The degenerate calendar isolates the trigger: term-end can
    // never fire here, so ANY candidate must be the arc resolution.
    let calendar = no_festivals();
    let input = CloseSuggestionInput {
        arcs: &[arc_snapshot(&store, "arc.story.first")],
        threads: &[],
        calendar: &calendar,
        window: window(10, 25),
    };
    let report =
        detect_close_suggestions(&store, &cid, 25, "psug", 0, &input).expect("detection runs");

    // The candidate: ONE arc_resolved, evidence = the mutator event
    // (OQ-1 `{pass_id}#{step_seq}` derived-id form).
    assert_eq!(report.candidates.len(), 1, "one candidate per fired seam");
    let candidate = &report.candidates[0];
    assert_eq!(candidate.trigger, SeamTrigger::ArcResolved);
    assert_eq!(candidate.entities, vec![id("arc.story.first")]);
    assert_eq!(candidate.record_ids, vec!["parm#0".to_string()]);
    assert_eq!(candidate.days, vec![20]);

    // The approval reason: the T9 template — names the fired
    // candidate deterministically (Some ⇒ a pass hook would request).
    assert_eq!(
        report.approval_reason.as_deref(),
        Some("chapter close suggestions pending approval: arc_resolved:arc.story.first"),
        "the deterministic approval reason (T9 mirror)"
    );

    // The ROW: exactly one `chapter.suggest`, pinned field-by-field
    // (T9 reconcile-row shape: report verbatim, GM-visible, Authored).
    let rows = chapter_events(&store, "chapter.suggest");
    assert_eq!(rows.len(), 1, "ONE suggestion row per candidate");
    let row = &rows[0];
    assert_eq!(row.pass_id, "psug");
    assert_eq!(row.step_seq, 0);
    assert_eq!(
        row.day, 25,
        "the CALLER-SUPPLIED day, verbatim (no wall clock)"
    );
    assert_eq!(row.scope, "chapter");
    assert_eq!(row.rtype, "chapter.suggest");
    assert_eq!(row.visibility, Visibility::Gm);
    assert_eq!(row.provenance, Provenance::Authored);
    assert_eq!(
        row.payload,
        json!({
            "chapter_id": "chapter.act.one",
            "window": { "from": 10, "to": 25 },
            "trigger": "arc_resolved",
            "entities": ["arc.story.first"],
            "record_ids": ["parm#0"],
            "days": [20],
        }),
        "the candidate report VERBATIM (the T9 ruling — nothing wrapped)"
    );

    // THE KEY PIN: the chapter is STILL OPEN — a suggestion NEVER
    // closes; close happens only by re-entering close_chapter_pipeline.
    let chapter = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(chapter.is_open(), "a suggestion NEVER closes the chapter");
}

// --- pin 2: thread-cluster N=2 boundary (D3) --------------------------------------

#[test]
fn two_in_window_completions_form_one_cluster_candidate() {
    let ts = TempStore::new("cluster-two");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open chapter");

    // TWO threads completed in-window through the REAL mutator — the
    // completion events are the cluster's proof. Snapshot order is
    // REVERSED on purpose: the output must be canonical (ascending
    // entities, recall-order evidence), never input order.
    make_thread(&store, "thread.task.ledger");
    make_thread(&store, "thread.task.lantern");
    apply_thread_status(
        &store,
        &id("thread.task.ledger"),
        &ThreadStatus::Complete,
        21,
        "pthm",
        1,
    )
    .expect("complete ledger");
    apply_thread_status(
        &store,
        &id("thread.task.lantern"),
        &ThreadStatus::Complete,
        20,
        "pthm",
        0,
    )
    .expect("complete lantern");

    let calendar = no_festivals();
    let input = CloseSuggestionInput {
        arcs: &[],
        threads: &[
            thread_snapshot(&store, "thread.task.ledger"),
            thread_snapshot(&store, "thread.task.lantern"),
        ],
        calendar: &calendar,
        window: window(10, 25),
    };
    let report =
        detect_close_suggestions(&store, &cid, 25, "psug", 0, &input).expect("detection runs");

    // ONE cluster candidate aggregating both threads — canonical:
    // entities ascending, evidence in recall order (day, pass, step).
    assert_eq!(report.candidates.len(), 1, "ONE cluster candidate");
    let candidate = &report.candidates[0];
    assert_eq!(candidate.trigger, SeamTrigger::ThreadCluster);
    assert_eq!(
        candidate.entities,
        vec![id("thread.task.lantern"), id("thread.task.ledger")],
        "entities sorted ascending (canonical, not input order)"
    );
    assert_eq!(
        candidate.record_ids,
        vec!["pthm#0".to_string(), "pthm#1".to_string()],
        "evidence in recall order (day, pass_id, step_seq)"
    );
    assert_eq!(candidate.days, vec![20, 21]);
    assert_eq!(
        report.approval_reason.as_deref(),
        Some(
            "chapter close suggestions pending approval: thread_cluster:thread.task.lantern+thread.task.ledger"
        )
    );

    // ONE row, consecutive step_seq from the base, payload verbatim.
    let rows = chapter_events(&store, "chapter.suggest");
    assert_eq!(rows.len(), 1, "ONE row per candidate");
    assert_eq!(rows[0].step_seq, 0);
    assert_eq!(
        rows[0].payload,
        json!({
            "chapter_id": "chapter.act.one",
            "window": { "from": 10, "to": 25 },
            "trigger": "thread_cluster",
            "entities": ["thread.task.lantern", "thread.task.ledger"],
            "record_ids": ["pthm#0", "pthm#1"],
            "days": [20, 21],
        })
    );

    // The chapter is STILL OPEN (the cluster only SUGGESTS).
    let chapter = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(chapter.is_open(), "a suggestion NEVER closes the chapter");
}

#[test]
fn exactly_one_completion_suggests_nothing() {
    let ts = TempStore::new("cluster-one");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open chapter");

    // D3 boundary: exactly ONE in-window completion — below the
    // N=2 threshold, so NOTHING fires (zero rows, zero writes).
    make_thread(&store, "thread.task.lantern");
    apply_thread_status(
        &store,
        &id("thread.task.lantern"),
        &ThreadStatus::Complete,
        20,
        "pthm",
        0,
    )
    .expect("complete lantern");

    let calendar = no_festivals();
    let input = CloseSuggestionInput {
        arcs: &[],
        threads: &[thread_snapshot(&store, "thread.task.lantern")],
        calendar: &calendar,
        window: window(10, 25),
    };
    let report =
        detect_close_suggestions(&store, &cid, 25, "psug", 0, &input).expect("detection runs");

    assert!(report.candidates.is_empty(), "N=1 is below the threshold");
    assert_eq!(
        report.approval_reason, None,
        "None ⇒ no RequestApproval (the T9 None rule)"
    );
    assert!(
        chapter_events(&store, "chapter.suggest").is_empty(),
        "zero candidates ⇒ ZERO rows (no txn opened)"
    );
    let chapter = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(chapter.is_open(), "the chapter is untouched");
}

// --- pin 3: term-end (D2 default policy on the synthetic calendar) -----------------

#[test]
fn term_end_festival_in_window_suggests() {
    let ts = TempStore::new("term-end");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open chapter");

    // The synthetic calendar's last festival of the year (Harvest,
    // month 2 day 8) lands at year-1 day 17 and year-2 day 37; the
    // window [10, 40] captures BOTH and nothing else (the seams
    // fixture's pinned arithmetic).
    let calendar = synthetic();
    let input = CloseSuggestionInput {
        arcs: &[],
        threads: &[],
        calendar: &calendar,
        window: window(10, 40),
    };
    let report =
        detect_close_suggestions(&store, &cid, 40, "psug", 0, &input).expect("detection runs");

    // ONE term-end candidate — no entities, no chronicle evidence
    // (the festival days ARE the evidence).
    assert_eq!(report.candidates.len(), 1, "one term-end candidate");
    let candidate = &report.candidates[0];
    assert_eq!(candidate.trigger, SeamTrigger::TermEnd);
    assert!(candidate.entities.is_empty(), "term-end carries no entity");
    assert!(
        candidate.record_ids.is_empty(),
        "term-end has no record proof"
    );
    assert_eq!(candidate.days, vec![17, 37]);
    assert_eq!(
        report.approval_reason.as_deref(),
        Some("chapter close suggestions pending approval: term_end:17+37")
    );

    // ONE row, payload verbatim (empty entities/record_ids arrays —
    // the shape the seams candidate contract pins).
    let rows = chapter_events(&store, "chapter.suggest");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].step_seq, 0);
    assert_eq!(
        rows[0].payload,
        json!({
            "chapter_id": "chapter.act.one",
            "window": { "from": 10, "to": 40 },
            "trigger": "term_end",
            "entities": [],
            "record_ids": [],
            "days": [17, 37],
        })
    );
    let chapter = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(chapter.is_open(), "term-end only SUGGESTS");
}

#[test]
fn degenerate_no_festival_calendar_suggests_nothing() {
    let ts = TempStore::new("term-end-none");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open chapter");

    // The DEGENERATE calendar (zero festivals): the D2 default yields
    // nothing, and with no arcs/threads evidence NOTHING fires.
    let calendar = no_festivals();
    let input = CloseSuggestionInput {
        arcs: &[],
        threads: &[],
        calendar: &calendar,
        window: window(10, 40),
    };
    let report =
        detect_close_suggestions(&store, &cid, 40, "psug", 0, &input).expect("detection runs");

    assert!(report.candidates.is_empty(), "no festival ⇒ no term-end");
    assert_eq!(report.approval_reason, None);
    assert!(chapter_events(&store, "chapter.suggest").is_empty());
    let chapter = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(chapter.is_open(), "the chapter is untouched");
}

// --- extra imports + material fixtures (P3 runs the FULL close pipeline) -----------

use serious_tavern::compaction::content_hash_of;
use serious_tavern::memory::{SummaryRecord, create_summary};

/// Seed one summary row (any tier) — content `summary {id}`,
/// deterministic (chapter_close.rs verbatim).
fn seed_summary(
    store: &Store,
    id: &str,
    tier: i64,
    scope: Option<&str>,
    day: i64,
    sources: &[&str],
) {
    let content = format!("summary {id}");
    create_summary(
        store,
        &SummaryRecord {
            summary_id: id.to_string(),
            tier,
            scope: scope.map(str::to_string),
            content: content.clone(),
            content_hash: content_hash_of(&content),
            source_ids: sources.iter().map(|s| (*s).to_string()).collect(),
            day,
        },
    )
    .expect("seed summary");
}

/// Seed one REAL chronicle row (raw insert — the in-window distill
/// material the close pipeline recalls; chapter_close.rs verbatim).
fn seed_chronicle_row(store: &Store, row_id: &str, day: i64) {
    store
        .apply_write(&StoreWrite {
            table: "chronicle".to_string(),
            op: WriteOp::Insert,
            row: json!({
                "id": row_id,
                "pass_id": "pseed",
                "step_seq": 0,
                "day": day,
                "scope": "fixture",
                "type": "fixture.seed",
                "payload": "{}",
                "visibility": "gm",
                "provenance": "authored",
            }),
        })
        .expect("seed chronicle row");
}

/// Seed in-window distill material: ONE real chronicle row (day 10),
/// a tier-1 row citing it (day 10), and a tier-2 row citing the
/// tier-1 (day 11) — the close run is a REAL distill, not a P1 no-op.
fn seed_material(store: &Store) {
    seed_chronicle_row(store, "pc#0", 10);
    seed_summary(store, "pt#0", 1, None, 10, &["pc#0"]);
    seed_summary(store, "pt#1", 2, None, 11, &["pt#0"]);
}

// --- pin 4 (P3): the close run leaves live state BYTE-IDENTICAL -------------------

#[tokio::test]
async fn close_pipeline_leaves_live_state_byte_identical() {
    let ts = TempStore::new("p3-live-state");
    let store = ts.create();
    seed_char(&store, "char.npc.baker");
    let baker = id("char.npc.baker");
    seed_domain_rows(&store, &baker);
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open chapter");
    seed_material(&store);

    // The live-state tables the close pipeline must NOT touch (P3):
    // edges §4.2 (`edges`/`edge_evolution`), org cohesion §4.3
    // (`orgs`), inventories §4.4 (`item_catalog`/`item_owned`),
    // beliefs §5.3 (`beliefs`/`belief_evidence`), reputation §5.4
    // (`rep`). `summaries` + `save_refs` are EXCLUDED — the close
    // pipeline OWNS those surfaces (the distillate + the save tag).
    // All eight tables EXIST via Store::create (auto-created) — none
    // absent, none created here (the "record absent tables" ruling:
    // a missing table would fail the raw dump loudly, never be
    // fabricated).
    let tables = [
        "edges",
        "edge_evolution",
        "orgs",
        "item_catalog",
        "item_owned",
        "beliefs",
        "belief_evidence",
        "rep",
    ];
    let before: Vec<(String, String)> = tables
        .iter()
        .map(|table| ((*table).to_string(), raw_table_dump(ts.path(), table)))
        .collect();
    // Non-vacuity of the SEEDS: every primary table holds a real row
    // (the secondary evidence tables are empty by construction — the
    // T6 no-mutation precedent).
    for (table, dump) in &before {
        if table == "belief_evidence" || table == "edge_evolution" {
            continue;
        }
        assert!(!dump.is_empty(), "{table} must hold a seeded row");
    }

    // The FULL close run (4a fixtures: canned distill response).
    let (client, _) = sum_client(vec![digest("distillate D")]);
    let mut ctx = CompactionContext::new(&store, "pd", 20);
    let outcome = close_chapter_pipeline(&store, &cid, 20, "pclose", 1, &client, &mut ctx)
        .await
        .expect("the close commits");
    // Non-vacuity of the RUN: the close is real (chapter closed +
    // event landed) — the byte-identity below is over a run that
    // happened.
    assert_eq!(outcome.chapter.close_day, Some(20), "the run was real");
    assert_eq!(chapter_events(&store, "chapter.close").len(), 1);

    // Byte-identity: every live-state table dump is IDENTICAL
    // (committed-state raw dumps, sorted — the T6 pin surface).
    for (table, pre) in &before {
        assert_eq!(
            raw_table_dump(ts.path(), table),
            *pre,
            "table {table} must be byte-identical across the close run (P3)"
        );
    }
}

// --- pin 5: suggestion output determinism (run 2x ⇒ byte-identical) ----------------

/// One store's full suggestion setup + run (the determinism pin runs
/// this TWICE on independent stores — identical inputs must produce
/// identical outputs, D4: no wall clock anywhere).
fn run_suggestion_setup(ts: &TempStore) -> (Vec<ChronicleRecord>, Option<String>) {
    let store = ts.create();
    seed_char(&store, "char.npc.alia");
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open chapter");
    make_arc(&store, "arc.story.first", ArcStatus::Proposed);
    apply_arc_status(
        &store,
        &id("arc.story.first"),
        &ArcStatus::Resolved,
        20,
        "parm",
        0,
    )
    .expect("resolve arc");
    let calendar = synthetic();
    let input = CloseSuggestionInput {
        arcs: &[arc_snapshot(&store, "arc.story.first")],
        threads: &[],
        calendar: &calendar,
        window: window(10, 40),
    };
    let report =
        detect_close_suggestions(&store, &cid, 40, "psug", 0, &input).expect("detection runs");
    (
        chapter_events(&store, "chapter.suggest"),
        report.approval_reason,
    )
}

#[test]
fn suggestion_output_is_deterministic_across_stores() {
    // TWO independent stores, identical inputs ⇒ byte-identical rows
    // (every field, payload included) AND identical approval reasons.
    let ts_a = TempStore::new("determ-a");
    let ts_b = TempStore::new("determ-b");
    let (rows_a, reason_a) = run_suggestion_setup(&ts_a);
    let (rows_b, reason_b) = run_suggestion_setup(&ts_b);

    assert!(!rows_a.is_empty(), "non-vacuous: candidates fired");
    assert_eq!(rows_a.len(), rows_b.len(), "same row count");
    // The canonical ORDER is deterministic too: term-end (first
    // evidence day 17) precedes arc-resolution (day 20); step_seqs
    // are consecutive from the base in canonical order.
    assert_eq!(
        rows_a
            .iter()
            .map(|r| r.payload["trigger"].as_str().unwrap_or_default())
            .collect::<Vec<_>>(),
        vec!["term_end", "arc_resolved"],
        "canonical ordering (first evidence day) is deterministic"
    );
    for (index, (a, b)) in rows_a.iter().zip(rows_b.iter()).enumerate() {
        assert_eq!(a.step_seq, index, "consecutive step_seqs from the base");
        assert_eq!(a.pass_id, b.pass_id, "row {index}: pass_id identical");
        assert_eq!(a.step_seq, b.step_seq, "row {index}: step_seq identical");
        assert_eq!(a.day, b.day, "row {index}: day identical");
        assert_eq!(a.scope, b.scope, "row {index}: scope identical");
        assert_eq!(a.rtype, b.rtype, "row {index}: rtype identical");
        assert_eq!(a.payload, b.payload, "row {index}: payload identical");
        assert_eq!(
            a.visibility, b.visibility,
            "row {index}: visibility identical"
        );
        assert_eq!(
            a.provenance, b.provenance,
            "row {index}: provenance identical"
        );
    }
    assert_eq!(reason_a, reason_b, "approval reasons identical");
    assert!(reason_a.is_some(), "non-vacuous: reason fired");
}

// --- pin 6: approval-confirmed close wiring (suggestion ⇒ confirmed re-entry) ------

#[tokio::test]
async fn approval_confirmed_reentry_closes_the_chapter() {
    let ts = TempStore::new("approval-wiring");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open chapter");

    // The seam fires: the mutator resolves the arc in-window; the
    // driver SUGGESTS (rows + approval reason) — chapter STILL OPEN.
    make_arc(&store, "arc.story.first", ArcStatus::Proposed);
    apply_arc_status(
        &store,
        &id("arc.story.first"),
        &ArcStatus::Resolved,
        20,
        "parm",
        0,
    )
    .expect("resolve arc");
    seed_material(&store);
    let calendar = no_festivals();
    let input = CloseSuggestionInput {
        arcs: &[arc_snapshot(&store, "arc.story.first")],
        threads: &[],
        calendar: &calendar,
        window: window(10, 25),
    };
    let report =
        detect_close_suggestions(&store, &cid, 25, "psug", 0, &input).expect("detection runs");
    assert_eq!(report.candidates.len(), 1, "the seam fired");
    let reason = report
        .approval_reason
        .clone()
        .expect("a fired suggestion carries the approval reason");
    assert!(
        chapter_events(&store, "chapter.close").is_empty(),
        "open so far"
    );
    assert!(
        get_chapter(&store, &cid)
            .expect("get")
            .expect("row")
            .is_open(),
        "the suggestion leaves the chapter OPEN"
    );

    // THE CONFIRMED CLOSE: the approval surface (a future pass hook
    // attaching Effect::RequestApproval { reason }) is resolved, and
    // the confirmed act is re-entering close_chapter_pipeline — the
    // driver's documented close seam. The close COMMITS.
    let (client, _) = sum_client(vec![digest("distillate D")]);
    let mut ctx = CompactionContext::new(&store, "pd", 25);
    let outcome = close_chapter_pipeline(&store, &cid, 25, "pclose", 1, &client, &mut ctx)
        .await
        .expect("the confirmed close commits");
    assert_eq!(outcome.chapter.close_day, Some(25), "the chapter CLOSED");
    assert_eq!(
        chapter_events(&store, "chapter.close").len(),
        1,
        "one close event"
    );
    let chapter = get_chapter(&store, &cid).expect("get").expect("row");
    assert_eq!(chapter.close_day, Some(25), "the close is durable");

    // The suggestion rows SURVIVE the close (chronicle is
    // append-only — the suggestion history is part of the record).
    assert_eq!(
        chapter_events(&store, "chapter.suggest").len(),
        1,
        "suggestion rows survive the close"
    );
    assert!(
        reason.starts_with("chapter close suggestions pending approval:"),
        "reason shape"
    );
}
