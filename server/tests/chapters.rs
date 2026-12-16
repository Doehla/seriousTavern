//! T10 integration suite (task 0010): the `chapters` table — the
//! open→close lifecycle with pinned chronicle event rows (A5), the
//! six named guard errors (A4 + A2 range + A3 duplicate-id), and
//! mid-close atomicity via the REAL chronicle duplicate-id channel
//! (A6; T9 rollback precedent). Range-membership tests
//! (`chapter_range`) append at the bottom — session 2.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use serious_tavern::calendar::Date;
use serious_tavern::chapters::{
    Chapter, ChapterError, chapter_range, close_chapter, get_chapter, open_chapter,
};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter};
use serious_tavern::ids::{EntityId, IdError};
use serious_tavern::store::{EventRecord, Store, StoreWrite, WriteOp, create_event};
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
            "st-chapters-{}-{}-{}.doltlite",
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
/// lifecycle event queries — deterministic order from `chronicle::query`).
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

// --- §2 item 1: open→close cycle with pinned event rows -----------------------

#[test]
fn open_then_close_cycle_pins_event_rows() {
    let ts = TempStore::new("cycle");
    let store = ts.create();
    let cid = id("chapter.act.one");

    // open: the row (close_day NULL = open) + ONE `chapter.open`
    // event, inside one transaction.
    let opened = open_chapter(&store, &cid, 10, "p-cycle", 0).expect("open");
    assert_eq!(
        opened,
        Chapter {
            chapter_id: cid.clone(),
            open_day: 10,
            close_day: None,
        }
    );
    let row = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(row.is_open());
    assert_eq!(row.close_day, None);

    let opens = chapter_events(&store, "chapter.open");
    assert_eq!(opens.len(), 1, "exactly one open event: {opens:?}");
    let ev = &opens[0];
    assert_eq!(ev.pass_id, "p-cycle"); // addressing pinned (caller-provided)
    assert_eq!(ev.step_seq, 0);
    assert_eq!(ev.day, 10); // row day = boundary day (A5, derived)
    assert_eq!(ev.scope, "chapter");
    assert_eq!(ev.rtype, "chapter.open");
    assert_eq!(ev.visibility, Visibility::Gm);
    assert_eq!(ev.provenance, Provenance::Authored);
    assert_eq!(ev.payload, json!({ "chapter_id": "chapter.act.one" }));

    // close: the row (close_day fixed) + ONE `chapter.close` event
    // carrying the range {from, to} (A5 payload).
    let closed = close_chapter(&store, &cid, 20, "p-cycle", 1).expect("close");
    assert_eq!(
        closed,
        Chapter {
            chapter_id: cid.clone(),
            open_day: 10,
            close_day: Some(20),
        }
    );
    let row = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(!row.is_open());
    assert_eq!(row.close_day, Some(20));

    let closes = chapter_events(&store, "chapter.close");
    assert_eq!(closes.len(), 1, "exactly one close event: {closes:?}");
    let ev = &closes[0];
    assert_eq!(ev.pass_id, "p-cycle");
    assert_eq!(ev.step_seq, 1);
    assert_eq!(ev.day, 20); // row day = boundary day (A5, derived)
    assert_eq!(ev.scope, "chapter");
    assert_eq!(ev.rtype, "chapter.close");
    assert_eq!(ev.visibility, Visibility::Gm);
    assert_eq!(ev.provenance, Provenance::Authored);
    assert_eq!(
        ev.payload,
        json!({
            "chapter_id": "chapter.act.one",
            "range": { "from": 10, "to": 20 },
        })
    );
}

// --- §2 item 2: the six guard errors — each NAMED + pinpointed -----------------

#[test]
fn guard_close_on_closed_chapter() {
    let ts = TempStore::new("guard-closed");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "p-g1", 0).expect("open");
    close_chapter(&store, &cid, 20, "p-g1", 1).expect("close");
    let err = close_chapter(&store, &cid, 30, "p-g1", 2).expect_err("must refuse");
    assert!(
        matches!(err, ChapterError::ChapterAlreadyClosed { ref id } if id == "chapter.act.one"),
        "named + pinpointed: {err}"
    );
}

#[test]
fn guard_open_while_one_is_open() {
    let ts = TempStore::new("guard-open");
    let store = ts.create();
    open_chapter(&store, &id("chapter.act.one"), 10, "p-g2", 0).expect("open");
    let err = open_chapter(&store, &id("chapter.act.two"), 20, "p-g2", 1).expect_err("must refuse");
    assert!(
        matches!(err, ChapterError::OpenChapterExists { ref id } if id == "chapter.act.one"),
        "named + pinpointed (names the BLOCKING chapter): {err}"
    );
}

#[test]
fn guard_close_unknown_chapter() {
    let ts = TempStore::new("guard-unknown");
    let store = ts.create();
    let err =
        close_chapter(&store, &id("chapter.act.nope"), 20, "p-g3", 0).expect_err("must refuse");
    assert!(
        matches!(err, ChapterError::UnknownChapter { ref id } if id == "chapter.act.nope"),
        "named + pinpointed: {err}"
    );
}

#[test]
fn guard_close_day_before_open_day() {
    let ts = TempStore::new("guard-range");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "p-g4", 0).expect("open");
    let err = close_chapter(&store, &cid, 5, "p-g4", 1).expect_err("must refuse");
    assert!(
        matches!(err, ChapterError::InvalidChapterRange { from: 10, to: 5 }),
        "named + pinpointed (from=open_day, to=close_day): {err}"
    );
}

#[test]
fn guard_close_day_equality_pins_single_day_chapter() {
    let ts = TempStore::new("guard-equality");
    let store = ts.create();
    let cid = id("chapter.act.equal");
    open_chapter(&store, &cid, 10, "p-g4e", 0).expect("open");
    // close_day == open_day is VALID: the guard refuses only
    // close_day < open_day (A2) — a `<` → `<=` regression must fail
    // here (QA LOW defect, 2026-12-16).
    let closed = close_chapter(&store, &cid, 10, "p-g4e", 1).expect("single-day close");
    assert_eq!(closed.close_day, Some(10));
    let range = chapter_range(&store, &cid).expect("closed range readable");
    assert_eq!((range.from, range.to), (10, 10));
}

#[test]
fn guard_bad_domain_id() {
    let ts = TempStore::new("guard-domain");
    let store = ts.create();
    // open path: a non-`chapter` domain id refuses BEFORE anything
    // else (create_arc gate precedent).
    let err = open_chapter(&store, &id("arc.plot.one"), 10, "p-g5", 0).expect_err("must refuse");
    assert!(
        matches!(err, ChapterError::BadChapterId { ref raw } if raw == "arc.plot.one"),
        "named + pinpointed: {err}"
    );
    // close path: same gate.
    let err = close_chapter(&store, &id("char.npc.one"), 10, "p-g5", 1).expect_err("must refuse");
    assert!(
        matches!(err, ChapterError::BadChapterId { ref raw } if raw == "char.npc.one"),
        "named + pinpointed: {err}"
    );
}

#[test]
fn guard_duplicate_chapter_id() {
    let ts = TempStore::new("guard-dup");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "p-g6", 0).expect("open");
    // Duplicate ids ride the shared id machinery (A3): the named
    // IdError::DuplicateId, not a chapter error.
    let err = open_chapter(&store, &cid, 20, "p-g6", 1).expect_err("must refuse");
    assert!(
        matches!(err, ChapterError::Id(IdError::DuplicateId { ref id }) if id.as_str() == "chapter.act.one"),
        "named + pinpointed: {err}"
    );
}

// --- §2 item 4: atomicity via the REAL failure channel --------------------------

#[test]
fn close_atomicity_rolls_back_on_chronicle_collision() {
    let ts = TempStore::new("atomic");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "p-atomic", 0).expect("open");

    // Pre-insert the colliding chronicle row id that close's SECOND
    // write derives ({pass_id}#{step_seq} = "p-atomic#1") — the REAL
    // failure channel (T9 rollback precedent: DuplicateId, no mocks).
    // The collision rides the chronicle append's duplicate pre-check.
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

    let err = close_chapter(&store, &cid, 20, "p-atomic", 1).expect_err("close must fail");

    // (a) the REAL duplicate-id channel — flattened into Store with
    // the message verbatim (threads error-mapping precedent); the
    // message pins the colliding chronicle id.
    let msg = err.to_string();
    assert!(msg.contains("p-atomic#1"), "message pins the id: {msg}");
    assert!(matches!(err, ChapterError::Store(_)), "{err}");

    // (b) THE key abort proof: the staged chapters UPDATE rolled
    // back — the row is STILL OPEN.
    let row = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(row.is_open());
    assert_eq!(row.close_day, None);

    // (c) no close event landed (the aborted append is gone); the
    // open event is the only chapter event.
    assert!(chapter_events(&store, "chapter.close").is_empty());
    assert_eq!(chapter_events(&store, "chapter.open").len(), 1);
}

// --- §2 item 3: range-query surface tests (session 2 — chapter_range) -----------
//
// Range membership (seeded chronicle rows + event beats inside/outside
// the range, BOTH boundary days IN), ordering, and the named refusals
// for non-closed chapters (A7).

// --- §2 item 3 fixtures: scope + event + chronicle seeds ---------------------

/// Build the scope fixture the event builder anchors against (arcs.rs
/// scope_fixture verbatim): one region kind + the canonical anchor
/// instance (`create_event` refuses an unknown scope anchor).
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
}

/// Event record builder (arcs.rs T6-shape verbatim) for beat fixtures.
fn ev(event_id: &str, scheduled: i64) -> EventRecord {
    EventRecord {
        event_id: id(event_id),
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

/// A grammar-valid chronicle record fixture (arcs.rs rec() copy).
fn rec(pass_id: &str, step_seq: usize, day: i64, scope: &str, rtype: &str) -> ChronicleRecord {
    ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day,
        scope: scope.to_string(),
        rtype: rtype.to_string(),
        payload: json!({ "note": format!("{pass_id}/{step_seq}") }),
        visibility: Visibility::Player,
        provenance: Provenance::Simulated,
    }
}

#[test]
fn range_membership_pins_inclusive_window() {
    let ts = TempStore::new("range-membership");
    let store = ts.create();
    scope_fixture(&store);
    let cid = id("chapter.act.one");

    // Close a chapter over [10, 20]: addressing "p-range" steps 0/1,
    // so the lifecycle events are p-range#0 (day 10) / p-range#1
    // (day 20) — both INSIDE the window they define.
    open_chapter(&store, &cid, 10, "p-range", 0).expect("open");
    close_chapter(&store, &cid, 20, "p-range", 1).expect("close");

    // Seed chronicle rows: one day OUTSIDE each side + BOTH boundary
    // days (10, 20 — IN: pins the inclusive semantics) + one inside.
    for (step, day) in [(0usize, 9i64), (1, 10), (2, 15), (3, 20), (4, 21)] {
        chronicle::append(&store, &rec("p-seed", step, day, "story", "story.beat"))
            .expect("seed chronicle row");
    }

    // Seed event beats: days OUTSIDE each side + BOTH boundary days IN
    // + one inside; two beats on day 15 pin the (scheduled_date,
    // event_id) ordering.
    let beats = [
        ("event.story.d9", 9i64),
        ("event.story.d10", 10),
        ("event.story.alpha", 15),
        ("event.story.zulu", 15),
        ("event.story.d20", 20),
        ("event.story.d21", 21),
    ];
    for (raw, day) in beats {
        create_event(&store, &ev(raw, day)).expect("seed event");
    }

    let range = chapter_range(&store, &cid).expect("chapter_range");
    assert_eq!(range.chapter_id, cid);
    assert_eq!(range.from, 10);
    assert_eq!(range.to, 20);

    // Chronicle membership: EXACTLY the in-window rows — both boundary
    // days IN — plus the chapter's own lifecycle events (open day 10,
    // close day 20), in recall order (day, pass_id, step_seq); days
    // 9/21 excluded.
    let pinned: Vec<(i64, String, usize)> = range
        .records
        .iter()
        .map(|r| (r.day, r.pass_id.clone(), r.step_seq))
        .collect();
    assert_eq!(
        pinned,
        vec![
            (10, "p-range".to_string(), 0), // chapter.open — boundary IN
            (10, "p-seed".to_string(), 1),
            (15, "p-seed".to_string(), 2),
            (20, "p-range".to_string(), 1), // chapter.close — boundary IN
            (20, "p-seed".to_string(), 3),
        ],
        "in-window only, ordered (day, pass_id, step_seq)"
    );

    // Event beats: EXACTLY the in-range set, ordered by
    // (scheduled_date, event_id); days 9/21 excluded.
    let beat_ids: Vec<String> = range
        .event_ids
        .iter()
        .map(|e| e.as_str().to_string())
        .collect();
    assert_eq!(
        beat_ids,
        vec![
            "event.story.d10".to_string(),
            "event.story.alpha".to_string(),
            "event.story.zulu".to_string(),
            "event.story.d20".to_string(),
        ],
        "boundary days IN; same-day ordered by event_id"
    );
}

#[test]
fn range_refuses_open_and_unknown_chapters() {
    let ts = TempStore::new("range-still-open");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "p-open", 0).expect("open");

    // Open chapter: bounds are fixed only at close — the named refusal
    // (A7; pre-close inspection uses the raw query APIs).
    let err = chapter_range(&store, &cid).expect_err("must refuse");
    assert!(
        matches!(err, ChapterError::ChapterStillOpen { ref id } if id == "chapter.act.one"),
        "named + pinpointed: {err}"
    );

    // Unknown chapter: the named unknown-row refusal.
    let err = chapter_range(&store, &id("chapter.act.nope")).expect_err("must refuse");
    assert!(
        matches!(err, ChapterError::UnknownChapter { ref id } if id == "chapter.act.nope"),
        "named + pinpointed: {err}"
    );

    // Non-`chapter` domain: the shared id-domain gate (open/close
    // precedent — the range surface refuses identically).
    let err = chapter_range(&store, &id("arc.plot.one")).expect_err("must refuse");
    assert!(
        matches!(err, ChapterError::BadChapterId { ref raw } if raw == "arc.plot.one"),
        "named + pinpointed: {err}"
    );
}
