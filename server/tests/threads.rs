//! T2 integration suite (§5.2, task 0008-T2): the `threads` table —
//! DDL convergence, the create-time gate chain (grammar first,
//! liveness last), frozen status/clock_size (0008-D1/D2), the derived
//! progress clock (D3: summed from chronicle, never stored; honest —
//! no clamping, tension T4), the derived deadline-status view against
//! an INJECTED day (tension T5/AC7), retirement via tombstone (§1.8),
//! and the two-pass dangling report with its named objective-ref
//! exclusions (§1.2, tension T6). Every error path is a NAMED error.
//!
//! Rtype-grammar note (0008-T2-R1, resolved): the chronicle rtype
//! grammar was relaxed to admit exactly one optional dot (§5.2
//! L857-858's registered `thread.progress` type), so
//! [`append_thread_progress`] succeeds end-to-end through the real
//! chronicle boundary. The projection tests still seed raw
//! `chronicle` rows for the corrupt-payload refusal fixtures — the
//! chronicle DDL has no CHECK constraints, and the projection reads
//! raw rows.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;

use serious_tavern::calendar::Date;
use serious_tavern::characters::{Provenance as CharProvenance, create_character};
use serious_tavern::chronicle::{ChronicleRecord, Provenance as ChronicleProvenance};
use serious_tavern::ids::{EntityId, IdError, RefStatus};
use serious_tavern::orgs::{CohesionInputs, OrgStructure, Provenance as OrgProvenance, create_org};
use serious_tavern::store::{EventRecord, Store, create_event};
use serious_tavern::threads::{
    ClockSegment, DeadlineStatus, ObjectiveCondition, Thread, ThreadDeadline, ThreadError,
    ThreadStatus, append_thread_progress, create_thread, dangling_report, deadline_status,
    ensure_tables, get_thread, list_threads, retire_thread, thread_clock, update_thread,
};
use serious_tavern::tombstone;
use serious_tavern::visibility::Visibility;

// --- fixtures ------------------------------------------------------------------

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule;
/// arcs.rs TempStore verbatim).
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-threads-{}-{}-{}.doltlite",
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

/// Seed one live character (giver/participant liveness fixture;
/// arcs.rs seed_char verbatim).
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

/// Seed one live org (arcs.rs seed_org verbatim).
fn seed_org(store: &Store, raw: &str, label: &str) {
    create_org(
        store,
        &id(raw),
        "faction",
        OrgProvenance::Campaign,
        None,
        label,
        "Fixture org.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs::default(),
        "stable",
    )
    .expect("seed org");
}

/// Build the scope fixture the event builder anchors against (arcs.rs
/// scope_fixture verbatim).
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
}

/// Event record builder (T6 shape) for deadline-event fixtures.
fn ev(record_id: &str, scheduled: i64) -> EventRecord {
    EventRecord {
        event_id: id(record_id),
        scope_anchor: id("scope.region.theland"),
        scheduled_date: Date::try_from_day_number(scheduled).expect("valid day number"),
        window_start: None,
        window_end: None,
        player_agreed: false,
        undecided: false,
        world_event: false,
        visibility: Visibility::Player,
        prereqs: vec![],
        resource_reqs: vec![],
    }
}

/// Seed one live event (deadline-event-link fixture).
fn seed_event(store: &Store, raw: &str) {
    create_event(store, &ev(raw, 5)).expect("seed event");
}

/// Seed one live event WITH a wide window — proves the event-link
/// deadline path never consults the event's own window (§5.2
/// L870-872): the linked event's `scheduled_date` IS the deadline.
fn seed_event_with_window(store: &Store, raw: &str, scheduled: i64, w_start: i64, w_end: i64) {
    let mut record = ev(raw, scheduled);
    record.window_start = Some(Date::try_from_day_number(w_start).expect("valid day"));
    record.window_end = Some(Date::try_from_day_number(w_end).expect("valid day"));
    create_event(store, &record).expect("seed windowed event");
}

/// A grammar-valid `pred` objective condition (skips liveness until
/// T8/T9 — tension T1): the default objective for thread fixtures.
fn pred_cond() -> ObjectiveCondition {
    ObjectiveCondition::Pred(id("pred.check.anything"))
}

/// Create one thread fixture through the real gate chain (live char
/// giver + no participants by default) and return it.
fn make_thread(
    store: &Store,
    thread_id: &str,
    giver: &str,
    clock_size: i64,
    deadline: Option<ThreadDeadline>,
    visibility: Visibility,
) -> Thread {
    create_thread(
        store,
        &id(thread_id),
        &ThreadStatus::Open,
        &[pred_cond()],
        &id(giver),
        &[],
        clock_size,
        deadline,
        visibility,
    )
    .expect("create thread fixture")
}

/// Raw-SQL `chronicle` row insert (bypasses the append-side gates):
/// seeds a `thread.progress` row the projection reads — kept for the
/// corrupt-payload refusal fixtures (the chronicle DDL has no CHECK
/// constraints). The derived row id is `{pass_id}#{step_seq}`.
fn seed_raw_chronicle(store: &Store, pass_id: &str, step_seq: i64, payload: &serde_json::Value) {
    store
        .query(
            "INSERT INTO chronicle \
             (id, pass_id, step_seq, day, scope, type, payload, visibility, provenance) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(format!("{pass_id}#{step_seq}")),
                Value::Text(pass_id.to_string()),
                Value::Integer(step_seq),
                Value::Integer(1),
                Value::Text("scope.region.theland".to_string()),
                Value::Text("thread.progress".to_string()),
                Value::Text(payload.to_string()),
                Value::Text("player".to_string()),
                Value::Text("simulated".to_string()),
            ],
        )
        .expect("seed raw chronicle row");
}

/// Raw-SQL `threads` row insert (bypasses the create gates —
/// seed_raw_arc precedent) so a row can carry dead refs or corrupt
/// cells the write boundary would refuse.
#[allow(clippy::too_many_arguments)] // 12 params = the full row surface (DDL column-for-column)
fn seed_raw_thread(
    store: &Store,
    thread_id: &str,
    status: &str,
    objective: &str,
    giver: &str,
    participants: &str,
    clock_size: i64,
    deadline_event: Option<&str>,
    scheduled_day: Option<i64>,
    window_start: Option<i64>,
    window_end: Option<i64>,
    visibility: &str,
) {
    store
        .query(
            "INSERT INTO threads \
             (thread_id, status, objective, giver, participants, clock_size, \
              deadline_event, scheduled_day, window_start, window_end, visibility) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(thread_id.to_string()),
                Value::Text(status.to_string()),
                Value::Text(objective.to_string()),
                Value::Text(giver.to_string()),
                Value::Text(participants.to_string()),
                Value::Integer(clock_size),
                deadline_event
                    .map(|s| Value::Text(s.to_string()))
                    .unwrap_or(Value::Null),
                scheduled_day.map(Value::Integer).unwrap_or(Value::Null),
                window_start.map(Value::Integer).unwrap_or(Value::Null),
                window_end.map(Value::Integer).unwrap_or(Value::Null),
                Value::Text(visibility.to_string()),
            ],
        )
        .expect("seed raw thread row");
}

/// A grammar-valid `thread.progress` chronicle record fixture.
fn prog_rec(
    pass_id: &str,
    step_seq: usize,
    thread: &str,
    segments: i64,
    evidence: &str,
) -> ChronicleRecord {
    ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day: 1,
        // Word-segment scope: records riding the real append boundary
        // must satisfy the strict §1.2 scope grammar (0008-T2-R1
        // relaxed the RTYPE grammar only; scope is untouched).
        scope: "town".to_string(),
        rtype: "thread.progress".to_string(),
        payload: json!({ "thread": thread, "segments": segments, "evidence": evidence }),
        visibility: Visibility::Player,
        provenance: ChronicleProvenance::Simulated,
    }
}

/// A raw-seeded increment payload for the projection fixtures.
fn prog_payload(thread: &str, segments: i64, evidence: &str) -> serde_json::Value {
    json!({ "thread": thread, "segments": segments, "evidence": evidence })
}

fn report_has(report: &serious_tavern::ids::DanglingReport, raw: &str, status: RefStatus) -> bool {
    report
        .entries
        .iter()
        .any(|e| e.id.as_str() == raw && e.status == status)
}

// --- area 1: schema convergence (D7 group: schema, 1) ----------------------------

#[test]
fn schema_threads_table_created_and_converges_on_open() {
    let tmp = TempStore::new("schema");
    {
        let store = tmp.create();
        // ensure_tables is idempotent (re-run on every create/open).
        ensure_tables(&store).expect("re-run ensure_tables");
        // The full 11-column surface exists: a missing or renamed
        // column fails this query (the row mapper depends on it).
        store
            .query(
                "SELECT thread_id, status, objective, giver, participants, clock_size, \
                 deadline_event, scheduled_day, window_start, window_end, visibility \
                 FROM threads",
                &[],
            )
            .expect("threads table has the full column surface");
        seed_char(&store, "char.npc.alia");
        make_thread(
            &store,
            "thread.main.keep",
            "char.npc.alia",
            3,
            None,
            Visibility::Player,
        );
    }
    // Reopen: Store::open re-runs the ensure chain — the table
    // converges and existing rows survive untouched.
    let store = Store::open(tmp.path()).expect("reopen store");
    let thread = get_thread(&store, &id("thread.main.keep"), None)
        .expect("get after reopen")
        .expect("row survives reopen");
    assert_eq!(thread.id.as_str(), "thread.main.keep");
    assert_eq!(thread.clock_size, 3);
}

// --- area 2: create-time gates (D7 group: create gates, 10) -----------------------

#[test]
fn create_rejects_non_thread_domain_id() {
    let tmp = TempStore::new("gate-domain");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    // Grammar first: any non-`thread.*` id refuses as BadThreadId,
    // verbatim (arcs BadArcId gate precedent).
    for raw in ["char.npc.alia", "arc.main.quest", "org.faction.lantern"] {
        let err = create_thread(
            &store,
            &id(raw),
            &ThreadStatus::Open,
            &[pred_cond()],
            &id("char.npc.alia"),
            &[],
            1,
            None,
            Visibility::Player,
        )
        .expect_err("non-thread domain refuses");
        assert!(
            matches!(&err, ThreadError::BadThreadId { raw: r } if r == raw),
            "expected BadThreadId for {raw}, got {err:?}"
        );
    }
}

#[test]
fn create_rejects_duplicate_id() {
    let tmp = TempStore::new("gate-dup");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    make_thread(
        &store,
        "thread.main.dup",
        "char.npc.alia",
        2,
        None,
        Visibility::Player,
    );
    // The duplicate guard rides the shared id machinery (D5): the
    // error names the clashing id verbatim.
    let err = create_thread(
        &store,
        &id("thread.main.dup"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &id("char.npc.alia"),
        &[],
        2,
        None,
        Visibility::Player,
    )
    .expect_err("duplicate refuses");
    match err {
        ThreadError::Id(IdError::DuplicateId { id: dup }) => {
            assert_eq!(dup.as_str(), "thread.main.dup");
        }
        other => panic!("expected IdError::DuplicateId, got {other:?}"),
    }
}

#[test]
fn create_rejects_empty_objective() {
    let tmp = TempStore::new("gate-empty-obj");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    // §5.2 "machine-checkable, never prose alone": an empty objective
    // list refuses before any ref gate runs.
    let err = create_thread(
        &store,
        &id("thread.main.empty"),
        &ThreadStatus::Open,
        &[],
        &id("char.npc.alia"),
        &[],
        1,
        None,
        Visibility::Player,
    )
    .expect_err("empty objective refuses");
    assert!(matches!(err, ThreadError::EmptyObjective), "got {err:?}");
}

#[test]
fn create_chronicle_objective_requires_live_record() {
    let tmp = TempStore::new("gate-chron-obj");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    // An objective chronicle condition's (pass_id, step_seq) PK pair
    // must resolve against the chronicle table (write-time gate; the
    // derived row id is not an EntityId — tension T6).
    let err = create_thread(
        &store,
        &id("thread.main.chron"),
        &ThreadStatus::Open,
        &[ObjectiveCondition::Chronicle {
            pass_id: "pass.one".to_string(),
            step_seq: 7,
        }],
        &id("char.npc.alia"),
        &[],
        1,
        None,
        Visibility::Player,
    )
    .expect_err("unknown chronicle pair refuses");
    assert!(
        matches!(&err, ThreadError::UnknownChronicleObjective { pass_id, step_seq }
            if pass_id == "pass.one" && *step_seq == 7),
        "got {err:?}"
    );
    // The same pair with a live row creates cleanly.
    seed_raw_chronicle(&store, "pass.one", 7, &json!({}));
    let thread = create_thread(
        &store,
        &id("thread.main.chron"),
        &ThreadStatus::Open,
        &[ObjectiveCondition::Chronicle {
            pass_id: "pass.one".to_string(),
            step_seq: 7,
        }],
        &id("char.npc.alia"),
        &[],
        1,
        None,
        Visibility::Player,
    )
    .expect("live chronicle pair creates");
    assert_eq!(thread.objective.len(), 1);
}

#[test]
fn create_pred_objective_skips_liveness_check() {
    let tmp = TempStore::new("gate-pred-skip");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    // Tension T1: no predicate liveness table exists until T8/T9, so
    // `pred` conditions are GRAMMAR-ONLY — a pred ref to nothing
    // creates without a liveness refusal (arcs pred-skip precedent).
    let thread = create_thread(
        &store,
        &id("thread.main.pred"),
        &ThreadStatus::Open,
        &[ObjectiveCondition::Pred(id("pred.check.nonexistent"))],
        &id("char.npc.alia"),
        &[],
        1,
        None,
        Visibility::Player,
    )
    .expect("pred condition skips liveness");
    assert_eq!(
        thread.objective,
        vec![ObjectiveCondition::Pred(id("pred.check.nonexistent"))]
    );
}

#[test]
fn create_giver_domain_and_liveness_gates() {
    let tmp = TempStore::new("gate-giver");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    seed_org(&store, "org.faction.lantern", "Lantern");
    scope_fixture(&store);
    seed_event(&store, "event.main.beacon");
    // Grammar: a giver outside char/org refuses as BadGiver, verbatim.
    let err = create_thread(
        &store,
        &id("thread.main.g1"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &id("event.main.beacon"),
        &[],
        1,
        None,
        Visibility::Player,
    )
    .expect_err("event giver refuses");
    assert!(
        matches!(&err, ThreadError::BadGiver { raw } if raw == "event.main.beacon"),
        "got {err:?}"
    );
    // Liveness: grammar-valid but dead char/org givers refuse with
    // the named UnknownGiver error (thread id + offending ref).
    for dead in ["char.npc.ghost", "org.faction.ghost"] {
        let err = create_thread(
            &store,
            &id("thread.main.g2"),
            &ThreadStatus::Open,
            &[pred_cond()],
            &id(dead),
            &[],
            1,
            None,
            Visibility::Player,
        )
        .expect_err("dead giver refuses");
        assert!(
            matches!(&err, ThreadError::UnknownGiver { id, raw }
                if id == "thread.main.g2" && raw == dead),
            "got {err:?}"
        );
    }
    // Live char AND org givers both pass.
    for (i, live) in ["char.npc.alia", "org.faction.lantern"].iter().enumerate() {
        make_thread(
            &store,
            &format!("thread.main.ok{i}"),
            live,
            1,
            None,
            Visibility::Player,
        );
    }
}

#[test]
fn create_participant_domain_and_liveness_gates() {
    let tmp = TempStore::new("gate-part");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    seed_org(&store, "org.faction.lantern", "Lantern");
    // Grammar: participant domains are char/org only — an item or
    // thread ref refuses as BadParticipantRef before liveness.
    for bad in ["item.weapon.x", "thread.main.x", "event.main.x"] {
        let err = create_thread(
            &store,
            &id("thread.main.p1"),
            &ThreadStatus::Open,
            &[pred_cond()],
            &id("char.npc.alia"),
            &[id(bad)],
            1,
            None,
            Visibility::Player,
        )
        .expect_err("out-of-domain participant refuses");
        assert!(
            matches!(&err, ThreadError::BadParticipantRef { raw } if raw == bad),
            "got {err:?}"
        );
    }
    // Liveness: grammar-valid but dead refs refuse with the named
    // UnknownParticipantRef error.
    for dead in ["char.npc.ghost", "org.faction.ghost"] {
        let err = create_thread(
            &store,
            &id("thread.main.p2"),
            &ThreadStatus::Open,
            &[pred_cond()],
            &id("char.npc.alia"),
            &[id(dead)],
            1,
            None,
            Visibility::Player,
        )
        .expect_err("dead participant refuses");
        assert!(
            matches!(&err, ThreadError::UnknownParticipantRef { id, raw }
                if id == "thread.main.p2" && raw == dead),
            "got {err:?}"
        );
    }
    // Live char + org participants pass.
    let thread = create_thread(
        &store,
        &id("thread.main.p3"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &id("char.npc.alia"),
        &[id("char.npc.alia"), id("org.faction.lantern")],
        1,
        None,
        Visibility::Player,
    )
    .expect("live participants create");
    assert_eq!(thread.participants.len(), 2);
}

#[test]
fn create_rejects_bad_clock_size() {
    let tmp = TempStore::new("gate-clock");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    // The authored clock must have at least one segment to fill
    // (§5.2 L856-857); the value is named verbatim.
    for bad in [0, -3] {
        let err = create_thread(
            &store,
            &id("thread.main.c"),
            &ThreadStatus::Open,
            &[pred_cond()],
            &id("char.npc.alia"),
            &[],
            bad,
            None,
            Visibility::Player,
        )
        .expect_err("clock_size < 1 refuses");
        assert!(
            matches!(&err, ThreadError::BadClockSize { value } if *value == bad),
            "got {err:?}"
        );
    }
    // clock_size = 1 is the minimum legal value.
    let thread = make_thread(
        &store,
        "thread.main.c1",
        "char.npc.alia",
        1,
        None,
        Visibility::Player,
    );
    assert_eq!(thread.clock_size, 1);
}

#[test]
fn create_deadline_window_order_gate() {
    let tmp = TempStore::new("gate-window");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    // Window start after window end refuses (events BadWindow precedent).
    let err = create_thread(
        &store,
        &id("thread.main.w1"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &id("char.npc.alia"),
        &[],
        1,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).unwrap(),
            window_start: Some(Date::try_from_day_number(12).unwrap()),
            window_end: Some(Date::try_from_day_number(11).unwrap()),
        }),
        Visibility::Player,
    )
    .expect_err("inverted window refuses");
    assert!(matches!(err, ThreadError::BadDeadlineWindow), "got {err:?}");
    // A legal window (start <= end) and a window with only a start
    // both create.
    make_thread(
        &store,
        "thread.main.w2",
        "char.npc.alia",
        1,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).unwrap(),
            window_start: Some(Date::try_from_day_number(5).unwrap()),
            window_end: Some(Date::try_from_day_number(10).unwrap()),
        }),
        Visibility::Player,
    );
    make_thread(
        &store,
        "thread.main.w3",
        "char.npc.alia",
        1,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).unwrap(),
            window_start: Some(Date::try_from_day_number(3).unwrap()),
            window_end: None,
        }),
        Visibility::Player,
    );
}

#[test]
fn create_deadline_event_gate() {
    let tmp = TempStore::new("gate-deadline-event");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    scope_fixture(&store);
    seed_event(&store, "event.main.beacon");
    // Grammar: an event-link deadline is `event.*` only.
    let err = create_thread(
        &store,
        &id("thread.main.d1"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &id("char.npc.alia"),
        &[],
        1,
        Some(ThreadDeadline::Event(id("char.npc.alia"))),
        Visibility::Player,
    )
    .expect_err("non-event link refuses");
    assert!(matches!(err, ThreadError::BadDeadline), "got {err:?}");
    // Liveness: a grammar-valid but absent event refuses with the
    // named UnknownDeadlineEvent error.
    let err = create_thread(
        &store,
        &id("thread.main.d2"),
        &ThreadStatus::Open,
        &[pred_cond()],
        &id("char.npc.alia"),
        &[],
        1,
        Some(ThreadDeadline::Event(id("event.main.ghost"))),
        Visibility::Player,
    )
    .expect_err("dead event link refuses");
    assert!(
        matches!(&err, ThreadError::UnknownDeadlineEvent { id, raw }
            if id == "thread.main.d2" && raw == "event.main.ghost"),
        "got {err:?}"
    );
    // A live event link creates.
    let thread = make_thread(
        &store,
        "thread.main.d3",
        "char.npc.alia",
        1,
        Some(ThreadDeadline::Event(id("event.main.beacon"))),
        Visibility::Player,
    );
    assert_eq!(
        thread.deadline,
        Some(ThreadDeadline::Event(id("event.main.beacon")))
    );
}

// --- area 3: read surface (D7 group: read, 3) --------------------------------------

#[test]
fn get_thread_roundtrip_and_missing_none() {
    let tmp = TempStore::new("read-roundtrip");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    seed_org(&store, "org.faction.lantern", "Lantern");
    seed_raw_chronicle(&store, "pass.one", 3, &json!({}));
    // Full-surface round-trip: ordered objective (pred + chronicle
    // conditions), participants, scheduled deadline WITH window, gm
    // visibility — every field survives the store round-trip exactly.
    let objective = vec![
        pred_cond(),
        ObjectiveCondition::Chronicle {
            pass_id: "pass.one".to_string(),
            step_seq: 3,
        },
    ];
    let deadline = Some(ThreadDeadline::Scheduled {
        day: Date::try_from_day_number(10).unwrap(),
        window_start: Some(Date::try_from_day_number(5).unwrap()),
        window_end: Some(Date::try_from_day_number(10).unwrap()),
    });
    let created = create_thread(
        &store,
        &id("thread.main.full"),
        &ThreadStatus::Failed,
        &objective,
        &id("char.npc.alia"),
        &[id("char.npc.alia"), id("org.faction.lantern")],
        4,
        deadline.clone(),
        Visibility::Gm,
    )
    .expect("create full thread");
    let fetched = get_thread(&store, &id("thread.main.full"), None)
        .expect("get")
        .expect("row present");
    assert_eq!(fetched, created);
    assert_eq!(fetched.status, ThreadStatus::Failed);
    // Absent ids are Ok(None), never errors (arcs get_arc precedent).
    assert!(
        get_thread(&store, &id("thread.main.ghost"), None)
            .expect("get ghost")
            .is_none()
    );
}

#[test]
fn list_threads_orders_by_thread_id() {
    let tmp = TempStore::new("read-order");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    // Creation order is deliberately NOT alphabetical; the list is
    // ordered by thread_id (deterministic, §5.2).
    for raw in ["thread.main.zeta", "thread.main.alpha", "thread.main.mid"] {
        make_thread(&store, raw, "char.npc.alia", 1, None, Visibility::Player);
    }
    let listed = list_threads(&store, None).expect("list");
    let ids: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ids,
        ["thread.main.alpha", "thread.main.mid", "thread.main.zeta"]
    );
}

#[test]
fn read_surface_filters_gm_visibility() {
    let tmp = TempStore::new("read-visibility");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    make_thread(
        &store,
        "thread.gm.secret",
        "char.npc.alia",
        1,
        None,
        Visibility::Gm,
    );
    make_thread(
        &store,
        "thread.player.public",
        "char.npc.alia",
        1,
        None,
        Visibility::Player,
    );
    // GM view (audience None) sees everything.
    let gm_view = list_threads(&store, None).expect("list gm");
    assert_eq!(gm_view.len(), 2);
    // Player audience hides the gm-tagged thread — the layer FILTERS,
    // never deletes (§1.6).
    let player_view = list_threads(&store, Some(Visibility::Player)).expect("list player");
    assert_eq!(player_view.len(), 1);
    assert_eq!(player_view[0].id.as_str(), "thread.player.public");
    // GM audience sees both.
    let gm_audience = list_threads(&store, Some(Visibility::Gm)).expect("list gm audience");
    assert_eq!(gm_audience.len(), 2);
    // Point reads filter the same way.
    assert!(
        get_thread(&store, &id("thread.gm.secret"), Some(Visibility::Player))
            .expect("get")
            .is_none()
    );
    assert!(
        get_thread(&store, &id("thread.gm.secret"), None)
            .expect("get")
            .is_some()
    );
}

// --- area 4: update surface (D7 group: update, 3) ------------------------------------

#[test]
fn update_thread_patch_semantics() {
    let tmp = TempStore::new("update-patch");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    seed_char(&store, "char.npc.bran");
    seed_org(&store, "org.faction.lantern", "Lantern");
    seed_raw_chronicle(&store, "pass.two", 1, &json!({}));
    make_thread(
        &store,
        "thread.main.u",
        "char.npc.alia",
        2,
        None,
        Visibility::Player,
    );
    // Unknown threads refuse with the named error (fetch-mutable).
    let err = update_thread(
        &store,
        &id("thread.main.ghost"),
        None,
        None,
        None,
        None,
        None,
    )
    .expect_err("unknown refuses");
    assert!(
        matches!(&err, ThreadError::UnknownThread { id } if id == "thread.main.ghost"),
        "got {err:?}"
    );
    // All-None patch is a no-op that returns the unchanged thread.
    let unchanged = update_thread(&store, &id("thread.main.u"), None, None, None, None, None)
        .expect("no-op update");
    assert_eq!(unchanged.giver, id("char.npc.alia"));
    assert_eq!(unchanged.visibility, Visibility::Player);
    // Every present field group replaces (Some replaces; None keeps).
    let new_objective = vec![
        ObjectiveCondition::Chronicle {
            pass_id: "pass.two".to_string(),
            step_seq: 1,
        },
        pred_cond(),
    ];
    let updated = update_thread(
        &store,
        &id("thread.main.u"),
        Some(&new_objective),
        Some(&id("org.faction.lantern")),
        Some(&[id("char.npc.bran")]),
        None,
        Some(Visibility::Gm),
    )
    .expect("full update");
    assert_eq!(updated.objective, new_objective);
    assert_eq!(updated.giver, id("org.faction.lantern"));
    assert_eq!(updated.participants, vec![id("char.npc.bran")]);
    assert_eq!(updated.visibility, Visibility::Gm);
    // The persisted row matches the returned view.
    let fetched = get_thread(&store, &id("thread.main.u"), None)
        .expect("get")
        .expect("present");
    assert_eq!(fetched, updated);
}

#[test]
fn update_thread_deadline_encoding_and_gates() {
    let tmp = TempStore::new("update-deadline");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    scope_fixture(&store);
    seed_event(&store, "event.main.beacon");
    make_thread(
        &store,
        "thread.main.ud",
        "char.npc.alia",
        1,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).unwrap(),
            window_start: None,
            window_end: None,
        }),
        Visibility::Player,
    );
    // Some(None) CLEARS the deadline group to all-NULL.
    let cleared = update_thread(
        &store,
        &id("thread.main.ud"),
        None,
        None,
        None,
        Some(None),
        None,
    )
    .expect("clear deadline");
    assert_eq!(cleared.deadline, None);
    // Some(Some(...)) sets a new deadline (full gate re-run).
    let new_deadline = ThreadDeadline::Event(id("event.main.beacon"));
    let set = update_thread(
        &store,
        &id("thread.main.ud"),
        None,
        None,
        None,
        Some(Some(new_deadline.clone())),
        None,
    )
    .expect("set deadline");
    assert_eq!(set.deadline, Some(new_deadline));
    // The gates re-run on update: dead event link, inverted window,
    // empty objective, dead giver all refuse with their named errors.
    let err = update_thread(
        &store,
        &id("thread.main.ud"),
        None,
        None,
        None,
        Some(Some(ThreadDeadline::Event(id("event.main.ghost")))),
        None,
    )
    .expect_err("dead event link refuses");
    assert!(
        matches!(err, ThreadError::UnknownDeadlineEvent { .. }),
        "got {err:?}"
    );
    let err = update_thread(
        &store,
        &id("thread.main.ud"),
        None,
        None,
        None,
        Some(Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).unwrap(),
            window_start: Some(Date::try_from_day_number(9).unwrap()),
            window_end: Some(Date::try_from_day_number(8).unwrap()),
        })),
        None,
    )
    .expect_err("inverted window refuses");
    assert!(matches!(err, ThreadError::BadDeadlineWindow), "got {err:?}");
    let err = update_thread(
        &store,
        &id("thread.main.ud"),
        Some(&[]),
        None,
        None,
        None,
        None,
    )
    .expect_err("empty objective refuses");
    assert!(matches!(err, ThreadError::EmptyObjective), "got {err:?}");
    let err = update_thread(
        &store,
        &id("thread.main.ud"),
        None,
        Some(&id("char.npc.ghost")),
        None,
        None,
        None,
    )
    .expect_err("dead giver refuses");
    assert!(
        matches!(err, ThreadError::UnknownGiver { .. }),
        "got {err:?}"
    );
}

#[test]
fn update_thread_freezes_status_and_clock_size() {
    let tmp = TempStore::new("update-frozen");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    // 0008-D1/D2: status and clock_size are FROZEN at creation — the
    // update surface has no parameters for either (compile-time
    // freeze), and the columns are never written afterwards.
    create_thread(
        &store,
        &id("thread.main.f"),
        &ThreadStatus::Complete,
        &[pred_cond()],
        &id("char.npc.alia"),
        &[],
        5,
        None,
        Visibility::Player,
    )
    .expect("create frozen thread");
    let updated = update_thread(
        &store,
        &id("thread.main.f"),
        Some(&[pred_cond()]),
        None,
        None,
        None,
        None,
    )
    .expect("update objective only");
    assert_eq!(updated.status, ThreadStatus::Complete);
    assert_eq!(updated.clock_size, 5);
    // The persisted row is untouched too (the columns are never
    // written — not merely returned unchanged).
    let rows = store
        .query(
            "SELECT status, clock_size FROM threads WHERE thread_id = ?",
            &[Value::Text("thread.main.f".to_string())],
        )
        .expect("query frozen columns");
    let row = rows.first().expect("row present");
    assert_eq!(row.get(0).and_then(|v| v.as_str()), Some("complete"));
    assert_eq!(row.get(1).and_then(|v| v.as_i64()), Some(5));
}

// --- area 5: retirement (D7 group: retire, 2) -----------------------------------------

#[test]
fn retire_thread_deletes_and_tombstones() {
    let tmp = TempStore::new("retire-ok");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    make_thread(
        &store,
        "thread.main.gone",
        "char.npc.alia",
        1,
        None,
        Visibility::Player,
    );
    retire_thread(&store, &id("thread.main.gone")).expect("retire");
    // Hard delete: the row is gone from the read surface.
    assert!(
        get_thread(&store, &id("thread.main.gone"), None)
            .expect("get")
            .is_none()
    );
    // ...and the retirement is tombstoned (retired != missing).
    let tombstoned = tombstone::index(&store).expect("tombstone index");
    assert!(tombstoned.contains(&id("thread.main.gone")));
    let rows = store
        .query(
            "SELECT reason FROM tombstone WHERE id = ?",
            &[Value::Text("thread.main.gone".to_string())],
        )
        .expect("query tombstone");
    assert_eq!(
        rows.first().and_then(|r| r.get(0)).and_then(|v| v.as_str()),
        Some("thread retired")
    );
}

#[test]
fn retire_unknown_thread_refuses_without_tombstone() {
    let tmp = TempStore::new("retire-unknown");
    let store = tmp.create();
    // Unknown ids refuse with the named error ...
    let err = retire_thread(&store, &id("thread.main.never")).expect_err("unknown refuses");
    assert!(
        matches!(&err, ThreadError::UnknownThread { id } if id == "thread.main.never"),
        "got {err:?}"
    );
    // ...and mint NO tombstone: a ref to a never-existent id must
    // classify Missing, not Retired (§1.2: retired != missing).
    let tombstoned = tombstone::index(&store).expect("tombstone index");
    assert!(!tombstoned.contains(&id("thread.main.never")));
}

// --- area 6: progress append gate (D7 group: progress append, 3) --------------------

/// A `thread.progress` record carrying a caller-chosen payload (the
/// rtype gate fixtures need wrong-rtype records; the payload fixtures
/// need arbitrary payloads under the right rtype).
fn prog_rec_payload(pass_id: &str, step_seq: usize, payload: serde_json::Value) -> ChronicleRecord {
    ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day: 1,
        // Word-segment scope: records riding the real append boundary
        // must satisfy the strict §1.2 scope grammar (0008-T2-R1
        // relaxed the RTYPE grammar only; scope is untouched).
        scope: "town".to_string(),
        rtype: "thread.progress".to_string(),
        payload,
        visibility: Visibility::Player,
        provenance: ChronicleProvenance::Simulated,
    }
}

#[test]
fn append_progress_rejects_wrong_rtype() {
    let tmp = TempStore::new("prog-rtype");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    make_thread(
        &store,
        "thread.main.live",
        "char.npc.alia",
        2,
        None,
        Visibility::Player,
    );
    // Only the exact rtype `thread.progress` routes to the progress
    // appender; near-misses refuse with the named error, verbatim.
    for wrong in ["thread_progress", "thread", "scene.note"] {
        let mut record = prog_rec("p1", 1, "thread.main.live", 1, "ev");
        record.rtype = wrong.to_string();
        let err = append_thread_progress(&store, &record).expect_err("wrong rtype refuses");
        assert!(
            matches!(&err, ThreadError::BadProgressRtype { raw } if raw == wrong),
            "got {err:?}"
        );
    }
}

#[test]
fn append_progress_rejects_bad_payloads() {
    let tmp = TempStore::new("prog-payload");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    make_thread(
        &store,
        "thread.main.live",
        "char.npc.alia",
        2,
        None,
        Visibility::Player,
    );
    // Strict increment grammar (§5.2 L858-864): every malformed shape
    // refuses with its named error BEFORE anything rides the chronicle.
    let cases: Vec<(serde_json::Value, ThreadError)> = vec![
        (
            json!("not-an-object"),
            // The implementation names the raw cell via the payload's
            // own JSON serialization (quotes included for a string).
            ThreadError::BadProgressPayload {
                raw: json!("not-an-object").to_string(),
            },
        ),
        (
            json!({ "segments": 1, "evidence": "e" }),
            ThreadError::BadProgressPayload {
                raw: json!({ "segments": 1, "evidence": "e" }).to_string(),
            },
        ),
        (
            json!({ "thread": "char.npc.alia", "segments": 1, "evidence": "e" }),
            ThreadError::BadProgressThread {
                raw: "char.npc.alia".to_string(),
            },
        ),
        (
            json!({ "thread": "Thread.main.x", "segments": 1, "evidence": "e" }),
            ThreadError::BadProgressThread {
                raw: "Thread.main.x".to_string(),
            },
        ),
        (
            json!({ "thread": "thread.main.live", "evidence": "e" }),
            ThreadError::BadProgressPayload {
                raw: json!({ "thread": "thread.main.live", "evidence": "e" }).to_string(),
            },
        ),
        (
            json!({ "thread": "thread.main.live", "segments": 0, "evidence": "e" }),
            ThreadError::BadProgressPayload {
                raw: json!({ "thread": "thread.main.live", "segments": 0, "evidence": "e" })
                    .to_string(),
            },
        ),
        (
            json!({ "thread": "thread.main.live", "segments": "2", "evidence": "e" }),
            ThreadError::BadProgressPayload {
                raw: json!({ "thread": "thread.main.live", "segments": "2", "evidence": "e" })
                    .to_string(),
            },
        ),
        (
            json!({ "thread": "thread.main.live", "segments": 1 }),
            ThreadError::BadProgressPayload {
                raw: json!({ "thread": "thread.main.live", "segments": 1 }).to_string(),
            },
        ),
        (
            json!({ "thread": "thread.main.live", "segments": 1, "evidence": 5 }),
            ThreadError::BadProgressPayload {
                raw: json!({ "thread": "thread.main.live", "segments": 1, "evidence": 5 })
                    .to_string(),
            },
        ),
    ];
    for (payload, expected) in cases {
        let err = append_thread_progress(&store, &prog_rec_payload("p1", 1, payload.clone()))
            .expect_err("malformed payload refuses");
        // Compare the error KIND + named payload verbatim (the raw
        // cell text is the payload's own serialization).
        assert_eq!(
            std::mem::discriminant(&err),
            std::mem::discriminant(&expected),
            "payload {payload} refused with {err:?}, expected {expected:?}"
        );
        match (&err, &expected) {
            (
                ThreadError::BadProgressPayload { raw: a },
                ThreadError::BadProgressPayload { raw: b },
            ) => {
                assert_eq!(a, b, "payload refusal must name the raw cell");
            }
            (
                ThreadError::BadProgressThread { raw: a },
                ThreadError::BadProgressThread { raw: b },
            ) => {
                assert_eq!(a, b, "thread refusal must name the raw ref");
            }
            _ => unreachable!("discriminants matched but variants differ"),
        }
    }
    // Nothing landed in the chronicle: refusals happen pre-append.
    let rows = store
        .query("SELECT COUNT(*) FROM chronicle", &[])
        .expect("count chronicle");
    assert_eq!(
        rows.first().and_then(|r| r.get(0)).and_then(|v| v.as_i64()),
        Some(0)
    );
}

#[test]
fn append_progress_roundtrip_lands_and_clock_reflects() {
    let tmp = TempStore::new("prog-live");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    make_thread(
        &store,
        "thread.main.live",
        "char.npc.alia",
        2,
        None,
        Visibility::Player,
    );
    // Dead thread: the increment's thread id must resolve to a live
    // thread row BEFORE anything rides the chronicle (loud fail kept).
    let err = append_thread_progress(&store, &prog_rec("p1", 1, "thread.main.ghost", 1, "ev"))
        .expect_err("dead thread refuses");
    assert!(
        matches!(&err, ThreadError::UnknownThread { id } if id == "thread.main.ghost"),
        "got {err:?}"
    );
    // HAPPY PATH (0008-T2-R1): the relaxed rtype grammar admits the
    // registered `thread.progress` type, so the append succeeds
    // end-to-end through the REAL chronicle boundary — the fixture
    // event lands and the derived clock reflects it (the ticket's
    // "fixture events → filled" acceptance, no raw SQL seeds).
    append_thread_progress(&store, &prog_rec("p1", 2, "thread.main.live", 2, "ev-a"))
        .expect("live thread + valid payload appends");
    // Extra keys are tolerated by the strict parser (T1 INFO-3
    // precedent) — they ride the real boundary too.
    append_thread_progress(
        &store,
        &prog_rec_payload(
            "p1",
            3,
            json!({
                "thread": "thread.main.live",
                "segments": 1,
                "evidence": "ev-b",
                "extra": true
            }),
        ),
    )
    .expect("extra keys tolerated");
    // Both increments landed as chronicle rows under the registered
    // rtype ...
    let rows = store
        .query(
            "SELECT COUNT(*) FROM chronicle WHERE type = 'thread.progress'",
            &[],
        )
        .expect("count progress rows");
    assert_eq!(
        rows.first().and_then(|r| r.get(0)).and_then(|v| v.as_i64()),
        Some(2)
    );
    // ... and the derived clock reflects them HONESTLY (filled 2+1,
    // provenance carried in PK order) through the real append path.
    let view = thread_clock(&store, &id("thread.main.live")).expect("clock");
    assert_eq!(view.filled, 3);
    assert_eq!(
        view.segments,
        vec![
            ClockSegment {
                pass_id: "p1".to_string(),
                step_seq: 2,
                segments: 2,
                evidence: "ev-a".to_string(),
            },
            ClockSegment {
                pass_id: "p1".to_string(),
                step_seq: 3,
                segments: 1,
                evidence: "ev-b".to_string(),
            },
        ],
        "segments must carry provenance in PK order"
    );
}

// --- area 7: clock projection (D7 group: projection, 3) --------------------------------

#[test]
fn thread_clock_sums_increments_with_provenance() {
    let tmp = TempStore::new("proj-sum");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    make_thread(
        &store,
        "thread.main.a",
        "char.npc.alia",
        4,
        None,
        Visibility::Player,
    );
    make_thread(
        &store,
        "thread.main.b",
        "char.npc.alia",
        9,
        None,
        Visibility::Player,
    );
    // Raw-seeded increments: two for thread A
    // across passes, one for thread B. The projection filters the
    // payload thread id in Rust and orders by the (pass_id, step_seq)
    // PK — deterministic (D3).
    seed_raw_chronicle(&store, "p2", 1, &prog_payload("thread.main.a", 1, "ev-a1"));
    seed_raw_chronicle(&store, "p1", 2, &prog_payload("thread.main.a", 2, "ev-a2"));
    seed_raw_chronicle(&store, "p1", 1, &prog_payload("thread.main.b", 5, "ev-b1"));
    let view_a = thread_clock(&store, &id("thread.main.a")).expect("clock a");
    assert_eq!(view_a.size, 4);
    assert_eq!(view_a.filled, 3);
    assert_eq!(
        view_a.segments,
        vec![
            ClockSegment {
                pass_id: "p1".to_string(),
                step_seq: 2,
                segments: 2,
                evidence: "ev-a2".to_string(),
            },
            ClockSegment {
                pass_id: "p2".to_string(),
                step_seq: 1,
                segments: 1,
                evidence: "ev-a1".to_string(),
            },
        ],
        "segments must carry provenance in PK order"
    );
    // Thread B sees only its own increments.
    let view_b = thread_clock(&store, &id("thread.main.b")).expect("clock b");
    assert_eq!(view_b.size, 9);
    assert_eq!(view_b.filled, 5);
    assert_eq!(view_b.segments.len(), 1);
}

#[test]
fn thread_clock_honest_sum_no_clamping() {
    let tmp = TempStore::new("proj-honest");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    make_thread(
        &store,
        "thread.main.over",
        "char.npc.alia",
        3,
        None,
        Visibility::Player,
    );
    make_thread(
        &store,
        "thread.main.neg",
        "char.npc.alia",
        5,
        None,
        Visibility::Player,
    );
    // Tension T4: `filled` sums HONESTLY — no clamping at 0 or at
    // `size`. Clamping would hide compensating corrections (§5.2
    // L860-862: "never rewriting the log").
    seed_raw_chronicle(&store, "p1", 1, &prog_payload("thread.main.over", 5, "e1"));
    seed_raw_chronicle(&store, "p1", 2, &prog_payload("thread.main.over", -2, "e2"));
    seed_raw_chronicle(&store, "p1", 3, &prog_payload("thread.main.over", 10, "e3"));
    let over = thread_clock(&store, &id("thread.main.over")).expect("clock over");
    assert_eq!(over.filled, 13, "overfill is reported, not clamped to size");
    assert_eq!(over.segments.len(), 3);
    // Negative-only clock: honest negative, not clamped at 0.
    seed_raw_chronicle(&store, "p2", 1, &prog_payload("thread.main.neg", -3, "e4"));
    let neg = thread_clock(&store, &id("thread.main.neg")).expect("clock neg");
    assert_eq!(neg.filled, -3, "correction is reported, not clamped at 0");
}

#[test]
fn thread_clock_refuses_malformed_and_unknown() {
    let tmp = TempStore::new("proj-malformed");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    make_thread(
        &store,
        "thread.main.a",
        "char.npc.alia",
        2,
        None,
        Visibility::Player,
    );
    // 0008-D4 fail-loud: a malformed payload ANYWHERE in the log
    // refuses the WHOLE projection — never silently under-count. The
    // malformed row belongs to thread B, yet thread A's view refuses.
    seed_raw_chronicle(
        &store,
        "p9",
        1,
        &json!({ "thread": "thread.main.b", "evidence": "e" }), // missing `segments`
    );
    let err = thread_clock(&store, &id("thread.main.a")).expect_err("malformed row refuses all");
    assert!(
        matches!(err, ThreadError::BadProgressPayload { .. }),
        "got {err:?}"
    );
    // Non-JSON payload TEXT refuses the same way (the payload cell
    // must parse as JSON).
    let tmp2 = TempStore::new("proj-notjson");
    let store2 = tmp2.create();
    seed_char(&store2, "char.npc.alia");
    make_thread(
        &store2,
        "thread.main.a",
        "char.npc.alia",
        2,
        None,
        Visibility::Player,
    );
    store2
        .query(
            "INSERT INTO chronicle \
             (id, pass_id, step_seq, day, scope, type, payload, visibility, provenance) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text("p8#1".to_string()),
                Value::Text("p8".to_string()),
                Value::Integer(1),
                Value::Integer(1),
                Value::Text("scope.region.theland".to_string()),
                Value::Text("thread.progress".to_string()),
                Value::Text("not json at all".to_string()),
                Value::Text("player".to_string()),
                Value::Text("simulated".to_string()),
            ],
        )
        .expect("seed non-json payload row");
    let err = thread_clock(&store2, &id("thread.main.a")).expect_err("non-json refuses");
    assert!(
        matches!(err, ThreadError::BadProgressPayload { .. }),
        "got {err:?}"
    );
    // Unknown threads refuse with the named error (no clock view for
    // a thread that does not exist — terminal after retirement).
    let err = thread_clock(&store2, &id("thread.main.ghost")).expect_err("unknown refuses");
    assert!(
        matches!(&err, ThreadError::UnknownThread { id } if id == "thread.main.ghost"),
        "got {err:?}"
    );
}

// --- area 8: deadline status view (D7 group: deadline_status, 3) ----------------------

#[test]
fn deadline_status_none_and_ontrack_boundary() {
    let tmp = TempStore::new("dl-none");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    // No deadline at all => Ok(None) (no status to derive).
    make_thread(
        &store,
        "thread.main.nx",
        "char.npc.alia",
        1,
        None,
        Visibility::Player,
    );
    assert_eq!(
        deadline_status(&store, &id("thread.main.nx"), 100).expect("status"),
        None
    );
    // Scheduled deadline: the deadline DAY itself is OnTrack —
    // overdue is strictly PAST the latest acceptable date (§3.6
    // L495-497).
    make_thread(
        &store,
        "thread.main.bound",
        "char.npc.alia",
        1,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).unwrap(),
            window_start: None,
            window_end: None,
        }),
        Visibility::Player,
    );
    for current in [0, 5, 9, 10] {
        assert_eq!(
            deadline_status(&store, &id("thread.main.bound"), current).expect("status"),
            Some(DeadlineStatus::OnTrack),
            "day {current} must be OnTrack"
        );
    }
    // Unknown threads refuse with the named error.
    let err = deadline_status(&store, &id("thread.main.ghost"), 1).expect_err("unknown refuses");
    assert!(
        matches!(&err, ThreadError::UnknownThread { id } if id == "thread.main.ghost"),
        "got {err:?}"
    );
}

#[test]
fn deadline_status_overdue_and_window_semantics() {
    let tmp = TempStore::new("dl-overdue");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    // Plain scheduled deadline: Overdue iff current > deadline day.
    make_thread(
        &store,
        "thread.main.plain",
        "char.npc.alia",
        1,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).unwrap(),
            window_start: None,
            window_end: None,
        }),
        Visibility::Player,
    );
    assert_eq!(
        deadline_status(&store, &id("thread.main.plain"), 10).expect("status"),
        Some(DeadlineStatus::OnTrack)
    );
    assert_eq!(
        deadline_status(&store, &id("thread.main.plain"), 11).expect("status"),
        Some(DeadlineStatus::Overdue)
    );
    // Windowed deadline: the effective date is window_end falling
    // back to the scheduled day. window_start NEVER makes anything
    // overdue — it only bounds the acceptable window.
    make_thread(
        &store,
        "thread.main.window",
        "char.npc.alia",
        1,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).unwrap(),
            window_start: Some(Date::try_from_day_number(5).unwrap()),
            window_end: Some(Date::try_from_day_number(10).unwrap()),
        }),
        Visibility::Player,
    );
    // Day 9: past window_start, inside the window => OnTrack.
    assert_eq!(
        deadline_status(&store, &id("thread.main.window"), 9).expect("status"),
        Some(DeadlineStatus::OnTrack)
    );
    // Day 11: strictly past window_end (the effective date) => Overdue.
    assert_eq!(
        deadline_status(&store, &id("thread.main.window"), 11).expect("status"),
        Some(DeadlineStatus::Overdue)
    );
}

#[test]
fn deadline_status_event_link_uses_event_date() {
    let tmp = TempStore::new("dl-event");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    scope_fixture(&store);
    // The linked event's `scheduled_date` (5) IS the deadline; its
    // window [1, 100] is NOT consulted (§5.2 L870-872) — day 6 is
    // Overdue even though the event's window_end is 100.
    seed_event_with_window(&store, "event.main.beacon", 5, 1, 100);
    make_thread(
        &store,
        "thread.main.linked",
        "char.npc.alia",
        1,
        Some(ThreadDeadline::Event(id("event.main.beacon"))),
        Visibility::Player,
    );
    assert_eq!(
        deadline_status(&store, &id("thread.main.linked"), 5).expect("status"),
        Some(DeadlineStatus::OnTrack)
    );
    assert_eq!(
        deadline_status(&store, &id("thread.main.linked"), 6).expect("status"),
        Some(DeadlineStatus::Overdue)
    );
    // A raw-seeded thread whose deadline_event names an absent event
    // refuses with the named error (the write gate would have
    // refused; the read side refuses corrupt rows loudly).
    seed_raw_thread(
        &store,
        "thread.main.orphan",
        "open",
        &json!([pred_cond_json()]).to_string(),
        "char.npc.alia",
        "[]",
        1,
        Some("event.main.ghost"),
        None,
        None,
        None,
        "player",
    );
    let err = deadline_status(&store, &id("thread.main.orphan"), 1).expect_err("orphan refuses");
    assert!(
        matches!(&err, ThreadError::UnknownDeadlineEvent { id, raw }
            if id == "thread.main.orphan" && raw == "event.main.ghost"),
        "got {err:?}"
    );
}

/// The strict JSON shape of the pred condition (raw-seed fixtures).
fn pred_cond_json() -> serde_json::Value {
    json!({ "kind": "pred", "id": "pred.check.anything" })
}

// --- area 9: dangling report (D7 group: dangling, 1) ------------------------------------

#[test]
fn dangling_report_classifies_and_excludes_objective() {
    let tmp = TempStore::new("dangling");
    let store = tmp.create();
    // A clean store reports nothing (pass-1 over empty tables).
    let clean = dangling_report(&store).expect("clean report");
    assert!(clean.is_empty());
    // Live refs resolve (and never appear in the report).
    seed_char(&store, "char.npc.alive");
    seed_org(&store, "org.faction.live", "Live");
    // Retired refs classify Retired — retired != missing (§1.2).
    tombstone::add(&store, &id("org.faction.gone"), "retired fixture").expect("tombstone org");
    tombstone::add(&store, &id("event.main.gone"), "retired event").expect("tombstone event");
    // A raw-seeded thread carries dead refs the write gates would
    // have refused: Missing giver, Retired participant, Retired
    // deadline event, plus objective refs that are EXCLUDED from the
    // report (tension T6: pred is grammar-only until T8/T9; chronicle
    // pairs are not EntityIds — write-time PK gating owns them).
    seed_raw_thread(
        &store,
        "thread.main.dang",
        "open",
        &json!([
            { "kind": "pred", "id": "pred.check.ghost" },
            { "kind": "chronicle", "pass_id": "pass.one", "step_seq": 1 },
        ])
        .to_string(),
        "char.npc.dead",
        &json!(["char.npc.alive", "org.faction.gone"]).to_string(),
        1,
        Some("event.main.gone"),
        None,
        None,
        None,
        "player",
    );
    let report = dangling_report(&store).expect("report");
    // Every ref classifies by its true status ...
    assert!(report_has(&report, "char.npc.dead", RefStatus::Missing));
    assert!(report_has(&report, "org.faction.gone", RefStatus::Retired));
    assert!(report_has(&report, "event.main.gone", RefStatus::Retired));
    // ... and NOTHING else: live refs are excluded, and the objective
    // pred/chronicle refs never enter the report (named exclusions).
    assert_eq!(report.entries.len(), 3, "report: {}", report.render());
    assert!(!report_has(&report, "char.npc.alive", RefStatus::Missing));
    assert!(!report_has(&report, "pred.check.ghost", RefStatus::Missing));
}

// --- area 10: read-side corrupt-row refusals (MINOR-1 follow-up: the
// five never-asserted named variants). Every fixture corrupts exactly
// ONE cell and keeps the rest of the row valid, so each refusal names
// the cell under test (parse order: deadline group -> giver -> id ->
// status -> objective -> participants -> clock_size -> visibility).
// The read side never checks ref liveness, so no live rows are needed.

/// MINOR-1: the read side refuses a corrupt `status` cell with the
/// named [`ThreadError::InvalidStatus`] variant (`parse_status` in
/// dal.rs), and the LIST path refuses loudly too — one corrupt row
/// fails the whole list, never a silent skip.
#[test]
fn read_refuses_corrupt_status_row() {
    let tmp = TempStore::new("corrupt-status");
    let store = tmp.create();
    seed_raw_thread(
        &store,
        "thread.main.corrupt",
        "bogus",
        &json!([pred_cond_json()]).to_string(),
        "char.npc.alia",
        "[]",
        1,
        None,
        None,
        None,
        None,
        "player",
    );
    let err =
        get_thread(&store, &id("thread.main.corrupt"), None).expect_err("corrupt status refuses");
    assert!(
        matches!(&err, ThreadError::InvalidStatus { raw } if raw == "bogus"),
        "got {err:?}"
    );
    // The list path refuses the same row with the same named error.
    let err = list_threads(&store, None).expect_err("corrupt row fails the list");
    assert!(
        matches!(&err, ThreadError::InvalidStatus { raw } if raw == "bogus"),
        "got {err:?}"
    );
}

/// MINOR-1: the read side refuses a corrupt `objective` cell with the
/// named [`ThreadError::BadObjective`] variant (`parse_objective` in
/// dal.rs) — BOTH refusal branches: a non-JSON cell and a well-formed
/// array carrying a malformed entry.
#[test]
fn read_refuses_corrupt_objective_row() {
    let tmp = TempStore::new("corrupt-objective");
    let store = tmp.create();
    // Branch one: the cell is not JSON at all.
    seed_raw_thread(
        &store,
        "thread.main.nojson",
        "open",
        "not-json",
        "char.npc.alia",
        "[]",
        1,
        None,
        None,
        None,
        None,
        "player",
    );
    let err = get_thread(&store, &id("thread.main.nojson"), None)
        .expect_err("non-JSON objective refuses");
    assert!(
        matches!(&err, ThreadError::BadObjective { raw } if raw == "not-json"),
        "got {err:?}"
    );
    // Branch two: a JSON array whose entry is malformed (unknown
    // `kind` tag) — the refusal carries the offending entry verbatim.
    let bad_entry = json!({ "kind": "bogus" });
    let expected_raw = bad_entry.to_string();
    seed_raw_thread(
        &store,
        "thread.main.badentry",
        "open",
        &json!([bad_entry]).to_string(),
        "char.npc.alia",
        "[]",
        1,
        None,
        None,
        None,
        None,
        "player",
    );
    let err = get_thread(&store, &id("thread.main.badentry"), None)
        .expect_err("malformed objective entry refuses");
    assert!(
        matches!(&err, ThreadError::BadObjective { raw } if *raw == expected_raw),
        "got {err:?}"
    );
}

/// MINOR-1: the read side refuses a corrupt `visibility` cell with the
/// named [`ThreadError::BadVisibility`] variant (`parse_visibility` in
/// dal.rs — the cell is neither `gm` nor `player`).
#[test]
fn read_refuses_corrupt_visibility_row() {
    let tmp = TempStore::new("corrupt-visibility");
    let store = tmp.create();
    seed_raw_thread(
        &store,
        "thread.main.corrupt",
        "open",
        &json!([pred_cond_json()]).to_string(),
        "char.npc.alia",
        "[]",
        1,
        None,
        None,
        None,
        None,
        "secret",
    );
    let err = get_thread(&store, &id("thread.main.corrupt"), None)
        .expect_err("corrupt visibility refuses");
    assert!(
        matches!(&err, ThreadError::BadVisibility { raw } if raw == "secret"),
        "got {err:?}"
    );
}

/// MINOR-1: the read side refuses a deadline column group carrying BOTH
/// representations (event link AND a scheduling column) with the named
/// [`ThreadError::BadDeadlineConflict`] variant (`parse_deadline` in
/// dal.rs). WRITE-SIDE NOTE (D5): `create_thread` takes the typed
/// [`ThreadDeadline`] enum, so the conflict is unrepresentable at the
/// write boundary — the read side is the ONLY firing site (the variant
/// doc says exactly this); the "on update" coverage rides
/// `update_thread`'s fetch-mutable gate, which parses the corrupt row
/// before ANY mutation.
#[test]
fn read_refuses_deadline_conflict_row() {
    let tmp = TempStore::new("deadline-conflict");
    let store = tmp.create();
    seed_raw_thread(
        &store,
        "thread.main.conflict",
        "open",
        &json!([pred_cond_json()]).to_string(),
        "char.npc.alia",
        "[]",
        1,
        Some("event.main.feast"),
        Some(5),
        None,
        None,
        "player",
    );
    let err = get_thread(&store, &id("thread.main.conflict"), None)
        .expect_err("both representations refuse");
    assert!(
        matches!(&err, ThreadError::BadDeadlineConflict),
        "got {err:?}"
    );
    // "On update": the fetch-mutable gate parses the row first, so the
    // named refusal fires before ANY mutation (the cells survive).
    let err = update_thread(
        &store,
        &id("thread.main.conflict"),
        None,
        None,
        None,
        None,
        None,
    )
    .expect_err("corrupt row refuses the update");
    assert!(
        matches!(&err, ThreadError::BadDeadlineConflict),
        "got {err:?}"
    );
    let rows = store
        .query(
            "SELECT deadline_event, scheduled_day FROM threads WHERE thread_id = ?",
            &[Value::Text("thread.main.conflict".to_string())],
        )
        .expect("raw select");
    let row = rows.first().expect("row survives");
    assert_eq!(
        row.get(0).and_then(|v| v.as_str()),
        Some("event.main.feast")
    );
    assert_eq!(row.get(1).and_then(|v| v.as_i64()), Some(5));
}

/// MINOR-1: the read side refuses a negative deadline day with the
/// named [`ThreadError::BadDeadlineDay`] variant (`parse_deadline` in
/// dal.rs — day numbers never precede the epoch, §3.4). WRITE-SIDE
/// NOTE (D5): the typed `Date` is non-negative by construction
/// (`CalendarError::DayBeforeEpoch` at the constructor), so no write
/// path can author one — the read side is the ONLY firing site; the
/// "on update" coverage rides `update_thread`'s fetch-mutable gate.
#[test]
fn read_refuses_negative_deadline_day_row() {
    let tmp = TempStore::new("deadline-negative-day");
    let store = tmp.create();
    seed_raw_thread(
        &store,
        "thread.main.negative",
        "open",
        &json!([pred_cond_json()]).to_string(),
        "char.npc.alia",
        "[]",
        1,
        None,
        Some(-5),
        None,
        None,
        "player",
    );
    let err =
        get_thread(&store, &id("thread.main.negative"), None).expect_err("negative day refuses");
    assert!(matches!(&err, ThreadError::BadDeadlineDay), "got {err:?}");
    let err = update_thread(
        &store,
        &id("thread.main.negative"),
        None,
        None,
        None,
        None,
        None,
    )
    .expect_err("corrupt row refuses the update");
    assert!(matches!(&err, ThreadError::BadDeadlineDay), "got {err:?}");
}
