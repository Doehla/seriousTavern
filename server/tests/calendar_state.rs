//! T7 integration suite (§3.4 calendar state): declaration records,
//! play-state lifecycle, the rollover predicate's agreement with the T2
//! pure logic, calendar-app style day entries with apply-time gating and
//! the two-pass load-time report (retired ≠ missing), manifest selection
//! validation, and ensure-tables convergence across create/open.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::calendar::{
    CalendarStateError, advance_day, dangling_report, declare_calendar, ensure_tables,
    entries_for_day, get_current_day, get_declaration, init_play_state, list_calendars,
    rollover_happened, schedule_event, standard_7x12, unschedule_event,
    validate_manifest_selection,
};
use serious_tavern::ids::EntityId;
use serious_tavern::store::{EventRecord, Store, Visibility, create_event, delete_event};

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
            "st-calstate-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        TempStore { path }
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

/// Build the scope fixture events anchor against (copied from the T6
/// suite): one region kind + the canonical anchor instance.
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
}

/// Event record builder (T6 shape) for entry-ref tests.
fn ev(id: &str, scheduled: i64) -> EventRecord {
    EventRecord {
        event_id: EntityId::parse(id).expect("valid event id"),
        scope_anchor: EntityId::parse("scope.region.theland").expect("anchor"),
        scheduled_date: serious_tavern::calendar::Date::try_from_day_number(scheduled)
            .expect("valid day number"),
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

/// The baseline declaration id used throughout (D3: `cal.standard.std7x12`).
fn cal_id() -> EntityId {
    EntityId::parse("cal.standard.std7x12").expect("valid cal id")
}

/// Seed a manifest selection row directly (set_manifest is campaign-
/// private; the OQ-2 kv table is stable).
fn seed_selection(store: &Store, cal: &str) {
    store
        .query(
            "INSERT OR REPLACE INTO manifest (key, value) VALUES ('selections.calendar_module', ?)",
            &[doltlite::Value::Text(cal.to_string())],
        )
        .expect("seed selection");
}

// --- 1. declaration round-trip ------------------------------------------------

#[test]
fn declaration_roundtrip() {
    let tmp = TempStore::new("decl");
    let store = tmp.create();
    let structure = standard_7x12();

    declare_calendar(&store, &cal_id(), &structure).expect("declare");

    // Serde round-trip is exact (equality on the parsed declaration).
    let got = get_declaration(&store, &cal_id())
        .expect("get")
        .expect("present");
    assert_eq!(got, structure);
    assert_eq!(list_calendars(&store).expect("list"), vec![cal_id()]);

    // Duplicate declaration rejected by name.
    let err = declare_calendar(&store, &cal_id(), &structure).expect_err("duplicate must reject");
    assert!(
        matches!(err, CalendarStateError::DuplicateDeclaration { ref cal_id } if cal_id == "cal.standard.std7x12"),
        "got {err:?}"
    );

    // Ids outside the `cal` domain reject by name. (Malformed-grammar ids
    // never reach the module — `EntityId::parse` rejects them upstream;
    // the domain gate is what T7 owns.)
    let err = declare_calendar(
        &store,
        &EntityId::parse("event.main.notcal").unwrap(),
        &structure,
    )
    .expect_err("non-cal domain must reject");
    assert!(
        matches!(err, CalendarStateError::MalformedId { .. }),
        "got {err:?}"
    );
}

// --- 2. corrupt structure blob is a named error -------------------------------

#[test]
fn corrupt_structure_is_named_error() {
    let tmp = TempStore::new("corrupt");
    let store = tmp.create();
    // Seed a raw row bypassing the write surface (corrupt-cell territory).
    store
        .query(
            "INSERT INTO cal_declarations (cal_id, structure) VALUES ('cal.standard.std7x12', 'not json')",
            &[],
        )
        .expect("seed corrupt row");

    let err = get_declaration(&store, &cal_id()).expect_err("corrupt blob must reject");
    assert!(
        matches!(err, CalendarStateError::CorruptStructure { .. }),
        "got {err:?}"
    );
    // The report/manifest paths still work off other tables — corruption
    // in one blob is named, never fatal to the whole module (T6 N3 split).
    assert!(list_calendars(&store).expect("list still works").len() == 1);
}

// --- 3. play state lifecycle ---------------------------------------------------

#[test]
fn play_state_lifecycle() {
    let tmp = TempStore::new("playstate");
    let store = tmp.create();

    // Uninitialized until first write.
    assert_eq!(get_current_day(&store).expect("get"), None);
    let err = advance_day(&store, 1).expect_err("advance before init must reject");
    assert!(
        matches!(err, CalendarStateError::UninitializedState),
        "got {err:?}"
    );

    // Negative init rejected by name.
    let err = init_play_state(&store, -1).expect_err("negative init must reject");
    assert!(
        matches!(err, CalendarStateError::BadDay { day: -1 }),
        "got {err:?}"
    );

    // Init + read back; advance returns the new day.
    init_play_state(&store, 0).expect("init");
    assert_eq!(get_current_day(&store).expect("get"), Some(0));
    assert_eq!(advance_day(&store, 5).expect("advance"), 5);
    assert_eq!(get_current_day(&store).expect("get"), Some(5));

    // Zero advance and negative results reject by name.
    let err = advance_day(&store, 0).expect_err("zero must reject");
    assert!(matches!(err, CalendarStateError::NoAdvance), "got {err:?}");
    let err = advance_day(&store, -10).expect_err("negative result must reject");
    assert!(
        matches!(err, CalendarStateError::BadDay { .. }),
        "got {err:?}"
    );
    assert_eq!(
        get_current_day(&store).expect("get"),
        Some(5),
        "rejected advance must not write"
    );

    // Re-init replaces (idempotent REPLACE semantics).
    init_play_state(&store, 42).expect("re-init");
    assert_eq!(get_current_day(&store).expect("get"), Some(42));

    // State persists across open.
    drop(store);
    let reopened = Store::open(tmp.path()).expect("open");
    assert_eq!(get_current_day(&reopened).expect("get"), Some(42));
}

#[test]
fn advance_overflow_is_named_error() {
    let tmp = TempStore::new("overflow");
    let store = tmp.create();

    // Overflow on a positive advance: named error (T2 Overflow precedent),
    // accurate message, and no write on rejection.
    init_play_state(&store, i64::MAX).expect("init");
    let err = advance_day(&store, 1).expect_err("overflow must reject");
    assert!(
        matches!(err, CalendarStateError::Overflow { day: i64::MAX }),
        "got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "day-number arithmetic from 9223372036854775807 overflows i64"
    );
    assert_eq!(
        get_current_day(&store).expect("get"),
        Some(i64::MAX),
        "rejected overflow must not write"
    );
}

// --- 4. rollover predicate agrees with the T2 pure logic ----------------------

#[test]
fn rollover_predicate_matches_pure_logic() {
    let tmp = TempStore::new("rollover");
    let store = tmp.create();
    let structure = standard_7x12();
    let year_length = i64::from(structure.year_length());
    declare_calendar(&store, &cal_id(), &structure).expect("declare");

    // Undeclared cal id → named error.
    let err = rollover_happened(&store, &EntityId::parse("cal.standard.absent").unwrap())
        .expect_err("undeclared must reject");
    assert!(
        matches!(err, CalendarStateError::UndeclaredModule { .. }),
        "got {err:?}"
    );

    // Uninitialized play state → named error.
    let err = rollover_happened(&store, &cal_id()).expect_err("uninitialized must reject");
    assert!(
        matches!(err, CalendarStateError::UninitializedState),
        "got {err:?}"
    );

    // The predicate's boundary IS the pure logic's year boundary: for any
    // day, rollover == (Ymd::from_date year >= 2), checked on both sides
    // of the boundary and just past it.
    init_play_state(&store, 0).expect("init");
    for day in [
        0,
        1,
        year_length - 1,
        year_length,
        year_length + 10,
        3 * year_length,
    ] {
        init_play_state(&store, day).expect("set day");
        let pure_year = serious_tavern::calendar::Ymd::from_date(
            serious_tavern::calendar::Date::try_from_day_number(day).expect("valid"),
            &structure,
        )
        .expect("decompose")
        .year;
        assert_eq!(
            rollover_happened(&store, &cal_id()).expect("predicate"),
            pure_year >= 2,
            "day {day}: predicate disagrees with pure logic (year {pure_year})"
        );
    }
}

// --- 5. event refs: apply-time gate + placement semantics ---------------------

#[test]
fn event_refs_resolve_and_gate() {
    let tmp = TempStore::new("refs");
    let store = tmp.create();
    scope_fixture(&store);

    let live = ev("event.main.gate-opens", 10);
    create_event(&store, &live).expect("create event");

    // Placement + ordered read-back (composite key dedups).
    schedule_event(&store, 10, &live.event_id).expect("schedule");
    let err =
        schedule_event(&store, 10, &live.event_id).expect_err("duplicate placement must reject");
    assert!(
        matches!(err, CalendarStateError::Store(_)),
        "duplicate placement surfaces as a store error (composite key, D6): got {err:?}"
    );
    assert_eq!(
        entries_for_day(&store, 10).expect("entries"),
        vec![live.event_id.clone()]
    );
    assert!(entries_for_day(&store, 11).expect("other day").is_empty());

    // Unknown event → named rejection (apply-time gate, §1.2).
    let err = schedule_event(&store, 10, &EntityId::parse("event.main.ghost").unwrap())
        .expect_err("unknown event must reject");
    assert!(
        matches!(err, CalendarStateError::UnknownEvent { .. }),
        "got {err:?}"
    );

    // Non-event ref → named rejection.
    let err = schedule_event(
        &store,
        10,
        &EntityId::parse("scope.region.theland").unwrap(),
    )
    .expect_err("non-event ref must reject");
    assert!(
        matches!(err, CalendarStateError::BadRefDomain { .. }),
        "got {err:?}"
    );

    // Negative day → named rejection.
    let err = schedule_event(&store, -1, &live.event_id).expect_err("negative day");
    assert!(
        matches!(err, CalendarStateError::BadDay { .. }),
        "got {err:?}"
    );

    // Unschedulе removes the placement only — the event record survives.
    unschedule_event(&store, 10, &live.event_id).expect("unschedule");
    assert!(entries_for_day(&store, 10).expect("entries").is_empty());
    assert!(
        serious_tavern::store::get_event(&store, &live.event_id)
            .expect("get")
            .is_some(),
        "unschedule must not touch the event record"
    );
}

// --- 6. load-time dangling report: one report, retired ≠ missing -------------

/// Seed a placement row directly, bypassing the apply-time gate (the
/// report must never trust the write path).
fn seed_entry(store: &Store, day: i64, event_id: &str) {
    store
        .query(
            "INSERT INTO calendar_entries (entry_day, event_id) VALUES (?, ?)",
            &[
                doltlite::Value::Integer(day),
                doltlite::Value::Text(event_id.to_string()),
            ],
        )
        .expect("seed entry");
}

#[test]
fn dangling_report_collects_all() {
    let tmp = TempStore::new("report");
    let store = tmp.create();
    scope_fixture(&store);

    let doomed = ev("event.main.doomed-one", 2);
    create_event(&store, &doomed).expect("create doomed");

    // Seed placements directly: a ref to an event we will delete (→
    // Retired), a never-existed id (→ Missing), and a non-event ref (the
    // apply gate would have stopped it; seeded directly it classifies
    // Missing — the report never trusts the write path).
    seed_entry(&store, 2, "event.main.doomed-one");
    seed_entry(&store, 3, "event.main.never-existed");
    seed_entry(&store, 4, "cal.standard.std7x12");

    // Clean before the delete: the live ref leaves no entry.
    let report = dangling_report(&store).expect("report");
    assert!(
        !report
            .entries
            .iter()
            .any(|e| e.id.as_str() == "event.main.doomed-one")
    );

    // Delete the doomed event → its ref flips to Retired.
    delete_event(&store, &doomed.event_id, "test cleanup").expect("delete");

    let report = dangling_report(&store).expect("report");
    use serious_tavern::ids::RefStatus;
    let statuses: Vec<(&str, RefStatus)> = report
        .entries
        .iter()
        .map(|e| (e.id.as_str(), e.status))
        .collect();
    assert!(
        statuses.contains(&("event.main.doomed-one", RefStatus::Retired)),
        "retired missing: {statuses:?}"
    );
    assert!(
        statuses.contains(&("event.main.never-existed", RefStatus::Missing)),
        "missing missing: {statuses:?}"
    );
    assert!(
        statuses.contains(&("cal.standard.std7x12", RefStatus::Missing)),
        "non-event seeded ref missing: {statuses:?}"
    );
    // One report, every unresolved id — never one error per bad ref (§1.2).
    assert_eq!(report.entries.len(), 3);
}

// --- 7. manifest selection validation -----------------------------------------

#[test]
fn manifest_selection_validation() {
    let tmp = TempStore::new("manifest");
    let store = tmp.create();
    let structure = standard_7x12();

    // No selection at all → named error.
    let err = validate_manifest_selection(&store).expect_err("must reject");
    assert!(
        matches!(err, CalendarStateError::MissingSelection),
        "got {err:?}"
    );

    // Selection naming an undeclared calendar → named error.
    seed_selection(&store, "cal.standard.std7x12");
    let err = validate_manifest_selection(&store).expect_err("must reject");
    assert!(
        matches!(err, CalendarStateError::UndeclaredModule { .. }),
        "got {err:?}"
    );

    // Selection naming a declared calendar → accepted.
    declare_calendar(&store, &cal_id(), &structure).expect("declare");
    validate_manifest_selection(&store).expect("must accept");
}

// --- 8. ensure_tables converges across create/open -----------------------------

#[test]
fn ensure_tables_idempotent() {
    let tmp = TempStore::new("ensure");
    let store = tmp.create();
    // Re-running on an already-created store is a no-op (the create path
    // already ran it; open paths run it again — both must converge).
    ensure_tables(&store).expect("first run");
    ensure_tables(&store).expect("second run");
    drop(store);
    let reopened = Store::open(tmp.path()).expect("open");
    ensure_tables(&reopened).expect("open-path run");
    // Tables usable after convergence.
    init_play_state(&reopened, 0).expect("tables usable");
}
