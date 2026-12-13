//! T6 integration suite (§3.5/§3.6 events): CRUD + flag round-trips,
//! hidden/status derivation, the inclusive scheduled-date listing, the
//! two-pass dangling policy (apply-time gate + load-time report, retired
//! ≠ missing), resource-requirement contracts, and history served by the
//! existing chronicle index (no new history code in T6).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::calendar::Date;
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter};
use serious_tavern::ids::{EntityId, IdError, RefStatus};
use serious_tavern::store::{
    EventError, EventRecord, EventStatus, ResourceReq, Store, create_event, dangling_report,
    delete_event, get_event, list_events_scheduled_between, update_event,
};
use serious_tavern::tombstone;
use serious_tavern::visibility::Visibility;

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
            "st-events-{}-{}-{}.doltlite",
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

/// Build the scope fixture events anchor against: one region kind +
/// instance (the canonical anchor) plus a second instance for anchor
/// coverage.
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
    store
        .declare_scope_instance(
            "scope.region.marches",
            "region",
            Some("scope.region.theland"),
            "The Marches",
        )
        .expect("declare marches");
}

/// Day-number helper: grammar-valid dates only in tests (negative days
/// are corrupt-row territory, not test inputs).
fn day(n: i64) -> Date {
    Date::try_from_day_number(n).expect("valid day number")
}

/// Canonical event record builder: a proposed, player-facing event
/// anchored at `scope.region.theland`; tests override only what they
/// exercise (struct-update style via field assignment).
fn ev(id: &str, scheduled: i64) -> EventRecord {
    EventRecord {
        event_id: EntityId::parse(id).expect("valid event id"),
        scope_anchor: EntityId::parse("scope.region.theland").expect("anchor"),
        scheduled_date: day(scheduled),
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

/// Id of an event record (assertion helper).
fn event_ids(records: &[EventRecord]) -> Vec<String> {
    records
        .iter()
        .map(|r| r.event_id.as_str().to_string())
        .collect()
}

/// Seed one live catalog entry (task 0007-T5 seam flip: item-domain
/// resource reqs must name a LIVE `item_catalog` row).
fn seed_catalog_item(store: &Store, id: &str) {
    serious_tavern::items::create_catalog_item(
        store,
        &EntityId::parse(id).expect("valid item id"),
        serious_tavern::items::Provenance::Campaign,
        "Ration pack",
        "Standard travel rations.",
        "supplies",
        None,
        &serde_json::json!({}),
    )
    .expect("seed catalog item");
}

// --- group 1: CRUD + flag round-trips ----------------------------------------

#[test]
fn create_get_update_delete_roundtrip() {
    let tmp = TempStore::new("crud");
    let store = tmp.create();
    scope_fixture(&store);

    let record = ev("event.main.gate-opens", 10);
    create_event(&store, &record).expect("create");

    // Round-trip: every field survives the write/read boundary.
    let loaded = get_event(&store, &record.event_id)
        .expect("get")
        .expect("row present");
    assert_eq!(loaded, record);
    assert_eq!(loaded.status(), EventStatus::Undecided);

    // Update rewrites the full state (flags, window, prereqs, visibility).
    let mut updated = record.clone();
    updated.scheduled_date = day(12);
    updated.window_start = Some(day(11));
    updated.window_end = Some(day(13));
    updated.player_agreed = true;
    updated.world_event = true;
    updated.visibility = Visibility::Gm;
    updated.prereqs = vec![EntityId::parse("scope.region.marches").unwrap()];
    update_event(&store, &updated).expect("update");

    let reloaded = get_event(&store, &updated.event_id)
        .expect("get")
        .expect("row present");
    assert_eq!(reloaded, updated);
    assert!(reloaded.hidden());
    assert_eq!(reloaded.status(), EventStatus::Agreed);

    // Delete removes the row; get answers None.
    delete_event(&store, &updated.event_id, "test cleanup").expect("delete");
    assert!(
        get_event(&store, &updated.event_id)
            .expect("get after delete")
            .is_none()
    );
}

#[test]
fn missing_event_gets_none() {
    let tmp = TempStore::new("absent");
    let store = tmp.create();
    scope_fixture(&store);
    let absent =
        get_event(&store, &EntityId::parse("event.main.nothing").unwrap()).expect("get absent");
    assert!(absent.is_none());
}

// --- group 2: hidden + GM tag + status derivation -----------------------------

#[test]
fn hidden_is_gm_tag_and_status_follows_player_agreed() {
    let tmp = TempStore::new("flags");
    let store = tmp.create();
    scope_fixture(&store);

    // Hidden = §1.6 mapping: GM-tagged records are storyteller-only;
    // the flag is derived, never stored (present + tagged, never absent).
    let mut gm = ev("event.secret.hidden-lair", 1);
    gm.visibility = Visibility::Gm;
    create_event(&store, &gm).expect("create gm event");

    let plain = ev("event.main.open-road", 2);
    create_event(&store, &plain).expect("create player event");

    let gm_loaded = get_event(&store, &gm.event_id)
        .expect("get")
        .expect("present");
    let plain_loaded = get_event(&store, &plain.event_id)
        .expect("get")
        .expect("present");
    assert!(gm_loaded.hidden());
    assert!(!plain_loaded.hidden());

    // Pin the STORED text: bare lowercase literals (§1.6 / AC2), not
    // just the parsed round-trip.
    use doltlite::Value;
    let stored_visibility = |id: &str| {
        store
            .query(
                "SELECT visibility FROM events WHERE event_id = ?",
                &[Value::Text(id.to_string())],
            )
            .expect("probe visibility")[0]
            .get(0)
            .and_then(|v| v.as_str().map(String::from))
            .expect("visibility cell is text")
    };
    assert_eq!(stored_visibility("event.secret.hidden-lair"), "gm");
    assert_eq!(stored_visibility("event.main.open-road"), "player");

    // Status is derived: Agreed iff player_agreed (flags are mutually
    // exclusive, so the derived default covers the proposed state).
    assert_eq!(gm_loaded.status(), EventStatus::Undecided);
    assert_eq!(plain_loaded.status(), EventStatus::Undecided);
    let mut agreed = gm;
    agreed.player_agreed = true;
    assert_eq!(agreed.status(), EventStatus::Agreed);
    update_event(&store, &agreed).expect("agree");
    assert_eq!(
        get_event(&store, &agreed.event_id)
            .expect("get")
            .expect("present")
            .status(),
        EventStatus::Agreed
    );
}

// --- group 3: scheduled-date listing (§3.6) ------------------------------------

#[test]
fn scheduled_between_is_inclusive_and_ordered() {
    let tmp = TempStore::new("schedule");
    let store = tmp.create();
    scope_fixture(&store);

    // Same scheduled date, two ids: order must fall back to event_id.
    create_event(&store, &ev("event.main.zulu", 5)).expect("create zulu");
    create_event(&store, &ev("event.main.alpha", 5)).expect("create alpha");
    create_event(&store, &ev("event.main.mid", 7)).expect("create mid");
    create_event(&store, &ev("event.main.late", 9)).expect("create late");
    create_event(&store, &ev("event.main.early", 1)).expect("create early");

    // Both bounds inclusive; ordered by (scheduled_date, event_id).
    let window = list_events_scheduled_between(&store, day(5), day(9)).expect("query");
    assert_eq!(
        event_ids(&window),
        vec![
            "event.main.alpha",
            "event.main.zulu",
            "event.main.mid",
            "event.main.late",
        ]
    );

    // Inverted bounds answer empty (never panic, never wrap).
    let inverted = list_events_scheduled_between(&store, day(9), day(5)).expect("inverted");
    assert!(inverted.is_empty());

    // A window containing nothing answers empty.
    let empty = list_events_scheduled_between(&store, day(100), day(200)).expect("empty");
    assert!(empty.is_empty());
}

// --- group 4: two-pass dangling policy (§1.2) ----------------------------------

#[test]
fn apply_gate_rejects_missing_prereq_accepts_scope_and_grammar_only() {
    let tmp = TempStore::new("gate");
    let store = tmp.create();
    scope_fixture(&store);

    // Missing `event.*` prereq: the apply gate rejects with UnresolvedRefs
    // naming every missing id (sorted, deduped) — surfaced as EventError::Id.
    let mut bad = ev("event.main.broken", 1);
    bad.prereqs = vec![EntityId::parse("event.gone.nothere").unwrap()];
    let err = create_event(&store, &bad).expect_err("gate must reject");
    match err {
        EventError::Id(IdError::UnresolvedRefs { missing }) => {
            assert_eq!(
                missing.iter().map(EntityId::as_str).collect::<Vec<_>>(),
                vec!["event.gone.nothere"]
            );
        }
        other => panic!("expected UnresolvedRefs, got {other:?}"),
    }

    // A `scope.*` prereq resolves against the scope table (live set =
    // event ids ∪ scope-instance ids).
    let mut scoped = ev("event.main.scoped", 2);
    scoped.prereqs = vec![EntityId::parse("scope.region.marches").unwrap()];
    create_event(&store, &scoped).expect("scope prereq resolves");

    // `pred.*` prereq passes the gate: grammar-only until T8/T9 lands the
    // pred registration table (no table to resolve against yet).
    let mut pred = ev("event.main.predicated", 3);
    pred.prereqs = vec![EntityId::parse("pred.check.attack-roll").unwrap()];
    create_event(&store, &pred).expect("grammar-only pred passes gate");
}

/// Seed a row directly through the store (bypassing the apply gate —
/// the "same ref seeded directly" case of the T6 test plan).
fn seed_event(store: &Store, id: &str, anchor: &str, scheduled: i64, prereqs: &str) {
    use doltlite::Value;
    store
        .query(
            "INSERT INTO events (event_id, scope_anchor, scheduled_date, player_agreed, \
             undecided, world_event, visibility, prereqs, resource_reqs) \
             VALUES (?, ?, ?, 0, 0, 0, 'player', ?, '[]')",
            &[
                Value::Text(id.to_string()),
                Value::Text(anchor.to_string()),
                Value::Integer(scheduled),
                Value::Text(prereqs.to_string()),
            ],
        )
        .expect("seed event row");
}

#[test]
fn dangling_report_separates_retired_missing_and_skips_grammar_only() {
    let tmp = TempStore::new("report");
    let store = tmp.create();
    scope_fixture(&store);

    // A → B prereq; delete B ⇒ the ref classifies Retired (tombstoned),
    // never Missing (retired ≠ missing, §1.2).
    create_event(&store, &ev("event.main.helper", 1)).expect("create helper");
    let mut a = ev("event.main.dependent", 2);
    a.prereqs = vec![EntityId::parse("event.main.helper").unwrap()];
    create_event(&store, &a).expect("create dependent");
    delete_event(
        &store,
        &EntityId::parse("event.main.helper").unwrap(),
        "test cleanup",
    )
    .expect("delete helper");

    let report = dangling_report(&store).expect("report");
    let helper = report
        .entries
        .iter()
        .find(|e| e.id.as_str() == "event.main.helper")
        .expect("retired ref reported");
    assert_eq!(helper.status, RefStatus::Retired);

    // Seeded directly (gate bypassed): a missing `event.*` prereq AND a
    // dangling scope anchor both appear (MINOR-1 lesson: no ref column
    // skipped); a `pred.*` prereq leaves NO entry (grammar-only skip).
    seed_event(
        &store,
        "event.main.seeded",
        "scope.region.absent",
        5,
        r#"["event.gone.phantom", "pred.check.attack-roll"]"#,
    );
    let report = dangling_report(&store).expect("report 2");
    let statuses: Vec<(&str, RefStatus)> = report
        .entries
        .iter()
        .map(|e| (e.id.as_str(), e.status))
        .collect();
    assert!(statuses.contains(&("event.gone.phantom", RefStatus::Missing)));
    assert!(statuses.contains(&("scope.region.absent", RefStatus::Missing)));
    assert!(
        !statuses.iter().any(|(id, _)| id.starts_with("pred.")),
        "grammar-only pred refs must be skipped until T8/T9: {statuses:?}"
    );

    // Deterministic render: ids named, one per line.
    let rendered = report.render();
    assert!(rendered.contains("event.gone.phantom"));
    assert!(rendered.contains("scope.region.absent"));
}

#[test]
fn delete_missing_event_rejected_without_tombstone() {
    let tmp = TempStore::new("delete-missing");
    let store = tmp.create();

    // Deleting a never-existent id is rejected by name…
    let err = delete_event(
        &store,
        &EntityId::parse("event.main.never-was").unwrap(),
        "test",
    )
    .expect_err("delete must reject");
    assert!(
        matches!(
            err,
            EventError::UnknownEvent { ref event_id }
                if event_id == "event.main.never-was"
        ),
        "got {err:?}"
    );

    // …and mints NO tombstone: a ref to the id still classifies Missing,
    // never Retired (§1.2 — retired ids are ids that really existed).
    seed_event(
        &store,
        "event.main.seeded-ref",
        "scope.region.theland",
        7,
        r#"["event.main.never-was"]"#,
    );
    let report = dangling_report(&store).expect("report");
    let status = report
        .entries
        .iter()
        .find(|e| e.id.as_str() == "event.main.never-was")
        .expect("ref reported")
        .status;
    assert_eq!(
        status,
        RefStatus::Missing,
        "a never-existed id must not gain a tombstone"
    );
}

// --- group 5: resource requirements (§3.6) --------------------------------------

#[test]
fn resource_reqs_roundtrip_and_named_rejections() {
    let tmp = TempStore::new("resources");
    let store = tmp.create();
    scope_fixture(&store);
    // T5 seam flip: item-domain resource reqs resolve against live
    // catalog rows — seed the ref before creating the event.
    seed_catalog_item(&store, "item.catalog.ration-pack");

    // item.catalog.* with qty + resclass.* bare round-trip through
    // create/get.
    let mut record = ev("event.main.provision", 1);
    record.resource_reqs = vec![
        ResourceReq {
            id: EntityId::parse("item.catalog.ration-pack").unwrap(),
            qty: Some(3),
        },
        ResourceReq {
            id: EntityId::parse("resclass.trade.timber").unwrap(),
            qty: None,
        },
    ];
    create_event(&store, &record).expect("create with resource reqs");
    let loaded = get_event(&store, &record.event_id)
        .expect("get")
        .expect("present");
    assert_eq!(loaded.resource_reqs, record.resource_reqs);

    // Quantity 0 is rejected: quantities are ≥ 1 when present (§3.6).
    // The id is deliberately a non-resolvable `item.main.*` ref: the
    // qty gate (step 5b) fires BEFORE the item-domain gate (step 7b),
    // so this pins the validation-chain order.
    let mut zero = ev("event.main.zero-qty", 2);
    zero.resource_reqs = vec![ResourceReq {
        id: EntityId::parse("item.main.ration-pack").unwrap(),
        qty: Some(0),
    }];
    let err = create_event(&store, &zero).expect_err("qty 0 must reject");
    assert!(
        matches!(err, EventError::BadQty { ref raw } if raw == "item.main.ration-pack"),
        "expected BadQty naming the id, got {err:?}"
    );

    // Corrupt JSON body (seeded directly): named InvalidBody on read.
    seed_event(
        &store,
        "event.main.corrupt",
        "scope.region.theland",
        9,
        "not-json",
    );
    let err = list_events_scheduled_between(&store, day(9), day(9))
        .expect_err("corrupt JSON must reject");
    assert!(
        matches!(err, EventError::InvalidBody { ref raw } if raw == "not-json"),
        "expected InvalidBody naming the raw cell, got {err:?}"
    );
}

// --- group 6: history served by the chronicle index (§3.5) ----------------------

#[test]
fn event_history_is_served_by_the_chronicle_index() {
    let tmp = TempStore::new("history");
    let store = tmp.create();

    // §3.5's history class needs no event-table mechanism: a chronicle
    // record appended through the existing API is retrievable through
    // the (day, scope, type) index with a RecordFilter.
    let record = ChronicleRecord {
        pass_id: "pass-1".to_string(),
        step_seq: 0,
        day: 5,
        scope: "town".to_string(),
        rtype: "events".to_string(),
        payload: serde_json::json!({ "note": "the gate opened" }),
        visibility: Visibility::Player,
        provenance: Provenance::Simulated,
    };
    chronicle::append(&store, &record).expect("append");

    let found = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: Some(5),
            scope: Some("town".to_string()),
            rtype: Some("events".to_string()),
            visibility: None,
        },
        None,
    )
    .expect("query history");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].pass_id, "pass-1");

    // The index is real (OQ-2): the (day, scope, type) index exists.
    let idx = store
        .query(
            "SELECT name FROM sqlite_master WHERE type = 'index' \
             AND name = 'chronicle_day_scope_type'",
            &[],
        )
        .expect("index probe");
    assert_eq!(idx.len(), 1, "chronicle index must exist");
}

// --- group 7: named-error contracts ---------------------------------------------

#[test]
fn named_error_contracts() {
    let tmp = TempStore::new("errors");
    let store = tmp.create();
    scope_fixture(&store);

    // Non-`event` domain id (§3.5): grammar-valid, wrong domain.
    let mut wrong_domain = ev("event.main.placeholder", 1);
    wrong_domain.event_id = EntityId::parse("scope.region.theland").unwrap();
    let err = create_event(&store, &wrong_domain).expect_err("domain must reject");
    assert!(matches!(err, EventError::BadDomain { .. }), "got {err:?}");

    // Duplicate id: the create-time guard names the collision.
    let record = ev("event.main.twice", 2);
    create_event(&store, &record).expect("first create");
    let err = create_event(&store, &record).expect_err("duplicate must reject");
    assert!(
        matches!(err, EventError::DuplicateEvent { ref event_id } if event_id == "event.main.twice"),
        "got {err:?}"
    );

    // Update-on-missing: the inverted existence guard.
    let err = update_event(&store, &ev("event.main.absent", 3)).expect_err("update must reject");
    assert!(
        matches!(err, EventError::UnknownEvent { ref event_id } if event_id == "event.main.absent"),
        "got {err:?}"
    );

    // Unknown scope anchor: dedicated named error (lore pattern).
    let mut bad_anchor = ev("event.main.orphan", 4);
    bad_anchor.scope_anchor = EntityId::parse("scope.region.absent").expect("anchor");
    let err = create_event(&store, &bad_anchor).expect_err("anchor must reject");
    assert!(
        matches!(err, EventError::UnknownScopeAnchor { ref scope, .. } if scope == "scope.region.absent"),
        "got {err:?}"
    );

    // Contradictory flags: player_agreed ∧ undecided is undefined (§3.5).
    let mut contradicted = ev("event.main.contradiction", 5);
    contradicted.player_agreed = true;
    contradicted.undecided = true;
    let err = create_event(&store, &contradicted).expect_err("flags must reject");
    assert!(
        matches!(err, EventError::ContradictoryFlags { .. }),
        "got {err:?}"
    );

    // Inverted window: start after end (§3.6).
    let mut inverted = ev("event.main.inverted", 6);
    inverted.window_start = Some(day(10));
    inverted.window_end = Some(day(9));
    let err = create_event(&store, &inverted).expect_err("window must reject");
    assert!(matches!(err, EventError::BadWindow { .. }), "got {err:?}");

    // Bad ref domain: `cal.*` prereq is outside the §3.6 whitelist
    // (prereqs: event/pred/scope).
    let mut bad_ref = ev("event.main.bad-ref", 7);
    bad_ref.prereqs = vec![EntityId::parse("cal.day.firstday").unwrap()];
    let err = create_event(&store, &bad_ref).expect_err("ref domain must reject");
    assert!(
        matches!(err, EventError::BadRefDomain { ref raw } if raw == "cal.day.firstday"),
        "got {err:?}"
    );

    // Corrupt stored rows (seeded directly past the write paths): an
    // unparseable id and a negative day number are named, not panics.
    seed_event(&store, "broken", "scope.region.theland", 20, "[]");
    let err = list_events_scheduled_between(&store, day(20), day(20))
        .expect_err("malformed id must reject");
    assert!(
        matches!(err, EventError::MalformedId { ref raw } if raw == "broken"),
        "got {err:?}"
    );

    store
        .query(
            "INSERT INTO events (event_id, scope_anchor, scheduled_date, player_agreed, \
             undecided, world_event, visibility, prereqs, resource_reqs) \
             VALUES ('event.main.negative', 'scope.region.theland', -1, 0, 0, 0, 'player', '[]', '[]')",
            &[],
        )
        .expect("seed negative day");
    // A negative day number can never fall inside a valid query range
    // (dates are non-negative, §3.4), so the corrupt row is probed by id.
    let err = get_event(&store, &EntityId::parse("event.main.negative").unwrap())
        .expect_err("negative day must reject");
    assert!(matches!(err, EventError::BadDate { .. }), "got {err:?}");

    // A corrupt stored scope_anchor is named too (M1: the anchor parses
    // through the same id grammar; a corrupt cell → MalformedId, never a
    // silent String).
    seed_event(&store, "event.main.bad-anchor", "not an id", 21, "[]");
    let err = get_event(&store, &EntityId::parse("event.main.bad-anchor").unwrap())
        .expect_err("corrupt anchor must reject");
    assert!(
        matches!(err, EventError::MalformedId { ref raw } if raw == "not an id"),
        "got {err:?}"
    );
}

#[test]
fn delete_records_the_caller_reason_on_the_tombstone() {
    let tmp = TempStore::new("delete-reason");
    let store = tmp.create();
    scope_fixture(&store);

    let rec = ev("event.main.farewell", 3);
    create_event(&store, &rec).expect("create");
    delete_event(&store, &rec.event_id, "campaign end").expect("delete");

    // M2/D6: the tombstone carries the CALLER's reason — the read-back
    // pins the plumbing (reason replacement on re-add is migrations.rs).
    assert_eq!(
        tombstone::get(&store, &rec.event_id)
            .expect("tombstone read")
            .as_deref(),
        Some("campaign end")
    );
}
