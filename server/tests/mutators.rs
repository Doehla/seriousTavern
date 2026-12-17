//! T11 §2.1 integration suite: arc/thread status mutators — legal
//! transitions land the row + ONE chronicle event in ONE txn (event
//! shapes pinned field-by-field, T10 precedent), illegal transitions
//! refuse with NAMED errors and write nothing, mid-unit failure rolls
//! back BOTH writes (the REAL chronicle-collision channel), and
//! identical inputs reproduce byte-identical output (no wall clock).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use serious_tavern::arcs::{
    Arc, ArcError, ArcStatus, apply_arc_status, create_arc, get_arc, validate_arc_status,
};
use serious_tavern::characters::{Provenance as CharProvenance, create_character};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter};
use serious_tavern::ids::EntityId;
use serious_tavern::store::{Store, StoreWrite, WriteOp};
use serious_tavern::threads::{
    ObjectiveCondition, Thread, ThreadError, ThreadStatus, apply_thread_status, create_thread,
    get_thread, validate_thread_status,
};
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
            "st-mutators-{}-{}-{}.doltlite",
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

/// Create one arc fixture through the real gate chain (live char
/// stake, no participants/links/anchor) and return it.
fn make_arc(store: &Store, arc_id: &str, status: ArcStatus) -> Arc {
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
    .expect("create arc fixture")
}

/// A grammar-valid `pred` objective condition (threads.rs fixture
/// verbatim): the default objective for thread fixtures.
fn pred_cond() -> ObjectiveCondition {
    ObjectiveCondition::Pred(id("pred.check.anything"))
}

/// Create one thread fixture through the real gate chain (live char
/// giver, Open status) and return it.
fn make_thread(store: &Store, thread_id: &str) -> Thread {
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
    .expect("create thread fixture")
}

/// All chronicle rows with scope `arc` + the given rtype (the status
/// event queries — deterministic order from `chronicle::query`; T10
/// `chapter_events` precedent).
fn arc_events(store: &Store, rtype: &str) -> Vec<ChronicleRecord> {
    status_events(store, "arc", rtype)
}

fn thread_events(store: &Store, rtype: &str) -> Vec<ChronicleRecord> {
    status_events(store, "thread", rtype)
}

fn status_events(store: &Store, scope: &str, rtype: &str) -> Vec<ChronicleRecord> {
    chronicle::query(
        store,
        &RecordFilter {
            scope: Some(scope.to_string()),
            rtype: Some(rtype.to_string()),
            ..Default::default()
        },
        None,
    )
    .expect("query chronicle")
}

// --- §2.1 item (a)+(d): legal arc transitions land row + ONE event ----------------

#[test]
fn arc_legal_transitions_land_row_and_event() {
    let ts = TempStore::new("arc-legal");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");

    // The FULLY PINNED case: Proposed → Resolved as ONE txn — the row
    // flips AND exactly one `arc.status` event lands, every field
    // pinned (T10 open/close precedent).
    make_arc(&store, "arc.main.kindling", ArcStatus::Proposed);
    let updated = apply_arc_status(
        &store,
        &id("arc.main.kindling"),
        &ArcStatus::Resolved,
        42,
        "p-arc",
        0,
    )
    .expect("proposed -> resolved");
    assert_eq!(updated.status, ArcStatus::Resolved);
    let row = get_arc(&store, &id("arc.main.kindling"), None)
        .expect("get")
        .expect("row");
    assert_eq!(row, updated); // the read-back equals the returned record

    let events = arc_events(&store, "arc.status");
    assert_eq!(events.len(), 1, "exactly one status event: {events:?}");
    let ev = &events[0];
    assert_eq!(ev.pass_id, "p-arc"); // addressing pinned (caller-provided)
    assert_eq!(ev.step_seq, 0);
    assert_eq!(ev.day, 42); // the CALLER-SUPPLIED day, verbatim (no wall clock)
    assert_eq!(ev.scope, "arc");
    assert_eq!(ev.rtype, "arc.status");
    assert_eq!(ev.visibility, Visibility::Gm);
    assert_eq!(ev.provenance, Provenance::Authored);
    assert_eq!(
        ev.payload,
        json!({ "arc_id": "arc.main.kindling", "from": "proposed", "to": "resolved" })
    );

    // The remaining THREE legal pairs (closed lifecycle: every
    // Proposed/Active → Resolved | Abandoned combination).
    make_arc(&store, "arc.main.ember", ArcStatus::Active);
    let a = apply_arc_status(
        &store,
        &id("arc.main.ember"),
        &ArcStatus::Abandoned,
        43,
        "p-arc",
        1,
    )
    .expect("active -> abandoned");
    assert_eq!(a.status, ArcStatus::Abandoned);

    make_arc(&store, "arc.main.cinder", ArcStatus::Proposed);
    let b = apply_arc_status(
        &store,
        &id("arc.main.cinder"),
        &ArcStatus::Abandoned,
        44,
        "p-arc",
        2,
    )
    .expect("proposed -> abandoned");
    assert_eq!(b.status, ArcStatus::Abandoned);

    make_arc(&store, "arc.main.glow", ArcStatus::Active);
    let c = apply_arc_status(
        &store,
        &id("arc.main.glow"),
        &ArcStatus::Resolved,
        45,
        "p-arc",
        3,
    )
    .expect("active -> resolved");
    assert_eq!(c.status, ArcStatus::Resolved);

    // One event per transition — four total, in query order.
    let all = arc_events(&store, "arc.status");
    assert_eq!(all.len(), 4, "one event per transition: {all:?}");
    assert_eq!(
        all[1].payload,
        json!({ "arc_id": "arc.main.ember", "from": "active", "to": "abandoned" })
    );
    assert_eq!(
        all[3].payload,
        json!({ "arc_id": "arc.main.glow", "from": "active", "to": "resolved" })
    );
}

// --- §2.1 item (b): illegal arc transitions refuse, NAMED, writing nothing --------

#[test]
fn arc_guard_illegal_transitions() {
    let ts = TempStore::new("arc-guard");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");

    // One legal transition to seed a terminal row (its event is the
    // ONLY arc.status event the whole test may ever contain).
    make_arc(&store, "arc.main.kindling", ArcStatus::Proposed);
    apply_arc_status(
        &store,
        &id("arc.main.kindling"),
        &ArcStatus::Resolved,
        10,
        "p-g",
        0,
    )
    .expect("seed legal transition");
    make_arc(&store, "arc.main.abandoned", ArcStatus::Active);
    apply_arc_status(
        &store,
        &id("arc.main.abandoned"),
        &ArcStatus::Abandoned,
        11,
        "p-g",
        1,
    )
    .expect("seed second legal transition");

    // Re-resolve: a RESOLVED arc refuses Resolved again (no re-resolve).
    let err = apply_arc_status(
        &store,
        &id("arc.main.kindling"),
        &ArcStatus::Resolved,
        12,
        "p-g",
        2,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ArcError::IllegalTransition { ref id, ref from, ref to }
            if id == "arc.main.kindling" && from == "resolved" && to == "resolved"),
        "named + pinpointed: {err}"
    );

    // Resolved → Active: nothing leaves a terminal status.
    let err = apply_arc_status(
        &store,
        &id("arc.main.kindling"),
        &ArcStatus::Active,
        13,
        "p-g",
        3,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ArcError::IllegalTransition { ref from, ref to, .. }
            if from == "resolved" && to == "active"),
        "named + pinpointed: {err}"
    );

    // Abandoned → Proposed: same closed-lifecycle rule.
    let err = apply_arc_status(
        &store,
        &id("arc.main.abandoned"),
        &ArcStatus::Proposed,
        14,
        "p-g",
        4,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ArcError::IllegalTransition { ref id, ref from, ref to }
            if id == "arc.main.abandoned" && from == "abandoned" && to == "proposed"),
        "named + pinpointed: {err}"
    );

    // Same-status no-op (Proposed → Proposed): `to` outside the
    // terminal pair refuses identically.
    make_arc(&store, "arc.main.idle", ArcStatus::Proposed);
    let err = apply_arc_status(
        &store,
        &id("arc.main.idle"),
        &ArcStatus::Proposed,
        15,
        "p-g",
        5,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ArcError::IllegalTransition { ref id, .. } if id == "arc.main.idle"),
        "named + pinpointed: {err}"
    );

    // Unknown arc: the named unknown-row refusal (T10 precedent).
    let err = apply_arc_status(
        &store,
        &id("arc.main.nope"),
        &ArcStatus::Resolved,
        16,
        "p-g",
        6,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ArcError::UnknownArc { ref id } if id == "arc.main.nope"),
        "named + pinpointed: {err}"
    );

    // Non-`arc` domain: the shared id-domain gate refuses BEFORE the
    // row lookup (create_arc gate precedent).
    let err = apply_arc_status(
        &store,
        &id("char.npc.alia"),
        &ArcStatus::Resolved,
        17,
        "p-g",
        7,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ArcError::BadArcId { ref raw } if raw == "char.npc.alia"),
        "named + pinpointed: {err}"
    );

    // THE nothing-written proof: every refusal above left the rows
    // and the chronicle untouched — statuses unchanged, and the ONLY
    // arc.status events are the two seeded legal transitions.
    let kindling = get_arc(&store, &id("arc.main.kindling"), None)
        .expect("get")
        .expect("row");
    assert_eq!(kindling.status, ArcStatus::Resolved);
    let abandoned = get_arc(&store, &id("arc.main.abandoned"), None)
        .expect("get")
        .expect("row");
    assert_eq!(abandoned.status, ArcStatus::Abandoned);
    let idle = get_arc(&store, &id("arc.main.idle"), None)
        .expect("get")
        .expect("row");
    assert_eq!(idle.status, ArcStatus::Proposed);
    assert_eq!(arc_events(&store, "arc.status").len(), 2);
}

// --- §2.1 item (a)+(d): legal thread transitions land row + ONE event -------------

#[test]
fn thread_legal_transitions_land_row_and_event() {
    let ts = TempStore::new("thread-legal");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");

    // The FULLY PINNED case: Open → Complete as ONE txn (D1: the
    // thread mutator mirrors the arc one exactly).
    make_thread(&store, "thread.main.relay");
    let updated = apply_thread_status(
        &store,
        &id("thread.main.relay"),
        &ThreadStatus::Complete,
        50,
        "p-thr",
        0,
    )
    .expect("open -> complete");
    assert_eq!(updated.status, ThreadStatus::Complete);
    let row = get_thread(&store, &id("thread.main.relay"), None)
        .expect("get")
        .expect("row");
    assert_eq!(row, updated); // the read-back equals the returned record

    let events = thread_events(&store, "thread.status");
    assert_eq!(events.len(), 1, "exactly one status event: {events:?}");
    let ev = &events[0];
    assert_eq!(ev.pass_id, "p-thr"); // addressing pinned (caller-provided)
    assert_eq!(ev.step_seq, 0);
    assert_eq!(ev.day, 50); // the CALLER-SUPPLIED day, verbatim
    assert_eq!(ev.scope, "thread");
    assert_eq!(ev.rtype, "thread.status");
    assert_eq!(ev.visibility, Visibility::Gm);
    assert_eq!(ev.provenance, Provenance::Authored);
    assert_eq!(
        ev.payload,
        json!({ "thread_id": "thread.main.relay", "from": "open", "to": "complete" })
    );

    // The remaining TWO legal pairs (closed lifecycle: every Open →
    // Complete | Failed | Abandoned combination).
    make_thread(&store, "thread.main.smoke");
    let b = apply_thread_status(
        &store,
        &id("thread.main.smoke"),
        &ThreadStatus::Failed,
        51,
        "p-thr",
        1,
    )
    .expect("open -> failed");
    assert_eq!(b.status, ThreadStatus::Failed);

    make_thread(&store, "thread.main.echo");
    let c = apply_thread_status(
        &store,
        &id("thread.main.echo"),
        &ThreadStatus::Abandoned,
        52,
        "p-thr",
        2,
    )
    .expect("open -> abandoned");
    assert_eq!(c.status, ThreadStatus::Abandoned);

    let all = thread_events(&store, "thread.status");
    assert_eq!(all.len(), 3, "one event per transition: {all:?}");
    assert_eq!(
        all[2].payload,
        json!({ "thread_id": "thread.main.echo", "from": "open", "to": "abandoned" })
    );
}

// --- §2.1 item (b): illegal thread transitions refuse, NAMED, writing nothing ------

#[test]
fn thread_guard_illegal_transitions() {
    let ts = TempStore::new("thread-guard");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");

    // One legal transition to seed a terminal row (its event is the
    // ONLY thread.status event the whole test may ever contain).
    make_thread(&store, "thread.main.relay");
    apply_thread_status(
        &store,
        &id("thread.main.relay"),
        &ThreadStatus::Complete,
        10,
        "p-g",
        0,
    )
    .expect("seed legal transition");

    // Re-open: a COMPLETE thread refuses Open (nothing leaves a
    // terminal status).
    let err = apply_thread_status(
        &store,
        &id("thread.main.relay"),
        &ThreadStatus::Open,
        11,
        "p-g",
        1,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ThreadError::IllegalTransition { ref id, ref from, ref to }
            if id == "thread.main.relay" && from == "complete" && to == "open"),
        "named + pinpointed: {err}"
    );

    // Terminal → terminal: Complete → Failed refuses too.
    let err = apply_thread_status(
        &store,
        &id("thread.main.relay"),
        &ThreadStatus::Failed,
        12,
        "p-g",
        2,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ThreadError::IllegalTransition { ref from, ref to, .. }
            if from == "complete" && to == "failed"),
        "named + pinpointed: {err}"
    );

    // Same-status no-op (Open → Open): `to` outside the terminal pair
    // refuses identically.
    make_thread(&store, "thread.main.idle");
    let err = apply_thread_status(
        &store,
        &id("thread.main.idle"),
        &ThreadStatus::Open,
        13,
        "p-g",
        3,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ThreadError::IllegalTransition { ref id, .. } if id == "thread.main.idle"),
        "named + pinpointed: {err}"
    );

    // Unknown thread: the named unknown-row refusal.
    let err = apply_thread_status(
        &store,
        &id("thread.main.nope"),
        &ThreadStatus::Complete,
        14,
        "p-g",
        4,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ThreadError::UnknownThread { ref id } if id == "thread.main.nope"),
        "named + pinpointed: {err}"
    );

    // Non-`thread` domain: the shared id-domain gate refuses BEFORE
    // the row lookup.
    let err = apply_thread_status(
        &store,
        &id("char.npc.alia"),
        &ThreadStatus::Complete,
        15,
        "p-g",
        5,
    )
    .expect_err("must refuse");
    assert!(
        matches!(err, ThreadError::BadThreadId { ref raw } if raw == "char.npc.alia"),
        "named + pinpointed: {err}"
    );

    // THE nothing-written proof: rows and chronicle untouched.
    let relay = get_thread(&store, &id("thread.main.relay"), None)
        .expect("get")
        .expect("row");
    assert_eq!(relay.status, ThreadStatus::Complete);
    let idle = get_thread(&store, &id("thread.main.idle"), None)
        .expect("get")
        .expect("row");
    assert_eq!(idle.status, ThreadStatus::Open);
    assert_eq!(thread_events(&store, "thread.status").len(), 1);
}

// --- §2.1 item (c): atomicity via the REAL failure channel (T10 precedent) ---------

#[test]
fn arc_atomicity_rolls_back_on_chronicle_collision() {
    let ts = TempStore::new("arc-atomic");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");
    make_arc(&store, "arc.main.kindling", ArcStatus::Active);

    // Pre-insert the colliding chronicle row id that the mutator's
    // SECOND write derives ({pass_id}#{step_seq} = "p-atomic#1") —
    // the REAL failure channel (T10 precedent: DuplicateId, no mocks).
    store
        .apply_write(&StoreWrite {
            table: "chronicle".to_string(),
            op: WriteOp::Insert,
            row: json!({
                "id": "p-atomic#1",
                "pass_id": "p-atomic",
                "step_seq": 1,
                "day": 99,
                "scope": "fixture",
                "type": "fixture.collision",
                "payload": "{}",
                "visibility": "gm",
                "provenance": "authored",
            }),
        })
        .expect("seed collision row");

    let err = apply_arc_status(
        &store,
        &id("arc.main.kindling"),
        &ArcStatus::Resolved,
        20,
        "p-atomic",
        1,
    )
    .expect_err("apply must fail");

    // (a) the REAL duplicate-id channel — flattened into Store with
    // the message verbatim; the message pins the colliding id.
    let msg = err.to_string();
    assert!(msg.contains("p-atomic#1"), "message pins the id: {msg}");
    assert!(matches!(err, ArcError::Store(_)), "{err}");

    // (b) THE key abort proof: the staged status UPDATE rolled back —
    // the row is STILL active.
    let row = get_arc(&store, &id("arc.main.kindling"), None)
        .expect("get")
        .expect("row");
    assert_eq!(row.status, ArcStatus::Active);

    // (c) no status event landed (the aborted append is gone).
    assert!(arc_events(&store, "arc.status").is_empty());
}

#[test]
fn thread_atomicity_rolls_back_on_chronicle_collision() {
    let ts = TempStore::new("thread-atomic");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");
    make_thread(&store, "thread.main.relay");

    // Same REAL channel on the thread mutator (D1 symmetry).
    store
        .apply_write(&StoreWrite {
            table: "chronicle".to_string(),
            op: WriteOp::Insert,
            row: json!({
                "id": "p-tatomic#0",
                "pass_id": "p-tatomic",
                "step_seq": 0,
                "day": 99,
                "scope": "fixture",
                "type": "fixture.collision",
                "payload": "{}",
                "visibility": "gm",
                "provenance": "authored",
            }),
        })
        .expect("seed collision row");

    let err = apply_thread_status(
        &store,
        &id("thread.main.relay"),
        &ThreadStatus::Complete,
        20,
        "p-tatomic",
        0,
    )
    .expect_err("apply must fail");

    let msg = err.to_string();
    assert!(msg.contains("p-tatomic#0"), "message pins the id: {msg}");
    assert!(matches!(err, ThreadError::Store(_)), "{err}");

    // The row is STILL open, and no status event landed.
    let row = get_thread(&store, &id("thread.main.relay"), None)
        .expect("get")
        .expect("row");
    assert_eq!(row.status, ThreadStatus::Open);
    assert!(thread_events(&store, "thread.status").is_empty());
}

// --- §2.1 item (e): determinism — same input → same output ------------------------

#[test]
fn determinism_identical_inputs_reproduce_byte_identical_output() {
    // Two FRESH, identically seeded stores; the same call sequence on
    // each must produce byte-identical rows AND byte-identical event
    // records (no wall clock, no counter leakage — T10 precedent).
    let run = |label: &str| -> (Arc, Vec<ChronicleRecord>) {
        let ts = TempStore::new(label);
        let store = ts.create();
        seed_char(&store, "char.npc.alia");
        make_arc(&store, "arc.main.kindling", ArcStatus::Proposed);
        let arc = apply_arc_status(
            &store,
            &id("arc.main.kindling"),
            &ArcStatus::Resolved,
            7,
            "p-det",
            0,
        )
        .expect("legal transition");
        let events = arc_events(&store, "arc.status");
        (arc, events)
    };
    let (arc_a, events_a) = run("det-a");
    let (arc_b, events_b) = run("det-b");
    assert_eq!(arc_a, arc_b, "row output reproduces exactly");
    assert_eq!(events_a, events_b, "event output reproduces exactly");
    assert_eq!(events_a.len(), 1);

    // Same for the thread mutator.
    let run_thread = |label: &str| -> (Thread, Vec<ChronicleRecord>) {
        let ts = TempStore::new(label);
        let store = ts.create();
        seed_char(&store, "char.npc.alia");
        make_thread(&store, "thread.main.relay");
        let thread = apply_thread_status(
            &store,
            &id("thread.main.relay"),
            &ThreadStatus::Complete,
            9,
            "p-dett",
            2,
        )
        .expect("legal transition");
        let events = thread_events(&store, "thread.status");
        (thread, events)
    };
    let (th_a, th_ev_a) = run_thread("dett-a");
    let (th_b, th_ev_b) = run_thread("dett-b");
    assert_eq!(th_a, th_b, "row output reproduces exactly");
    assert_eq!(th_ev_a, th_ev_b, "event output reproduces exactly");
}

// --- validate is PURE: returns the current status, writes nothing ------------------

#[test]
fn validate_returns_current_status_without_writing() {
    let ts = TempStore::new("validate-pure");
    let store = ts.create();
    seed_char(&store, "char.npc.alia");
    make_arc(&store, "arc.main.kindling", ArcStatus::Active);
    make_thread(&store, "thread.main.relay");

    // The pure surface: legality-checked, NO writes.
    assert_eq!(
        validate_arc_status(&store, &id("arc.main.kindling"), &ArcStatus::Resolved)
            .expect("validate"),
        ArcStatus::Active
    );
    assert_eq!(
        validate_thread_status(&store, &id("thread.main.relay"), &ThreadStatus::Failed)
            .expect("validate"),
        ThreadStatus::Open
    );

    // Both rows untouched, no events anywhere.
    let arc = get_arc(&store, &id("arc.main.kindling"), None)
        .expect("get")
        .expect("row");
    assert_eq!(arc.status, ArcStatus::Active);
    let thread = get_thread(&store, &id("thread.main.relay"), None)
        .expect("get")
        .expect("row");
    assert_eq!(thread.status, ThreadStatus::Open);
    assert!(arc_events(&store, "arc.status").is_empty());
    assert!(thread_events(&store, "thread.status").is_empty());

    // The pure surface refuses identically to apply (same named errors).
    let err = validate_arc_status(&store, &id("arc.main.nope"), &ArcStatus::Resolved)
        .expect_err("must refuse");
    assert!(
        matches!(err, ArcError::UnknownArc { ref id } if id == "arc.main.nope"),
        "named + pinpointed: {err}"
    );
}
