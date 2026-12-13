//! T1 integration suite (§5.1, task 0008): the `arcs` table — CRUD
//! round-trips with ordered/dup ref arrays, the create-time gate chain
//! (grammar first, liveness last), the frozen-at-creation status (D2),
//! the grammar-only `chapter.*` seam (0008-D6), visibility-tagged reads
//! (§1.6), retirement via tombstone (§1.8), and the two-pass dangling
//! report with its named exclusions (§1.2, D5). Every error path is a
//! NAMED error.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;

use serious_tavern::arcs::{
    ArcError, ArcStatus, LinkedEventRef, create_arc, dangling_report, get_arc, list_arcs,
    retire_arc, update_arc,
};
use serious_tavern::calendar::Date;
use serious_tavern::characters::{
    Provenance as CharProvenance, create_character, retire_character,
};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance as ChronicleProvenance};
use serious_tavern::ids::{EntityId, IdError, RefStatus};
use serious_tavern::orgs::{CohesionInputs, OrgStructure, Provenance as OrgProvenance, create_org};
use serious_tavern::store::{EventRecord, Store, create_event};
use serious_tavern::tombstone;
use serious_tavern::visibility::Visibility;

// --- fixtures ------------------------------------------------------------------

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule;
/// characters.rs TempStore verbatim).
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-arcs-{}-{}-{}.doltlite",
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

/// Seed one live character (liveness fixture for stake/participant
/// gates).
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

/// Seed one live org (liveness fixture; items.rs seed_org precedent).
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

/// Build the scope fixture the event builder anchors against (copied
/// from the T6 suite): one region kind + the canonical anchor instance.
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
}

/// Event record builder (T6 shape) for beat fixtures.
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

/// Seed one live event (planned-beat fixture for linked-event gates).
fn seed_event(store: &Store, raw: &str) {
    create_event(store, &ev(raw, 5)).expect("seed event");
}

/// A grammar-valid chronicle record fixture (chronicle.rs rec() copy).
fn rec(pass_id: &str, step_seq: usize, day: i64, scope: &str, rtype: &str) -> ChronicleRecord {
    ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day,
        scope: scope.to_string(),
        rtype: rtype.to_string(),
        payload: json!({ "note": format!("{pass_id}/{step_seq}") }),
        visibility: Visibility::Player,
        provenance: ChronicleProvenance::Simulated,
    }
}

/// Raw-SQL arc row insert (bypasses the create gates — seed_dangling_row
/// precedent) so a row can carry refs that dangle or are corrupt.
#[allow(clippy::too_many_arguments)] // 9 cells = the full row surface (DDL column-for-column)
fn seed_raw_arc(
    store: &Store,
    arc_id: &str,
    status: &str,
    stakes: &str,
    participants: &str,
    linked_events: &str,
    scope_anchor: Option<&str>,
    chapter_ref: Option<&str>,
    visibility: &str,
) {
    store
        .query(
            "INSERT INTO arcs \
             (arc_id, status, stakes, participants, linked_events, \
              scope_anchor, chapter_ref, visibility) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(arc_id.to_string()),
                Value::Text(status.to_string()),
                Value::Text(stakes.to_string()),
                Value::Text(participants.to_string()),
                Value::Text(linked_events.to_string()),
                scope_anchor
                    .map(|s| Value::Text(s.to_string()))
                    .unwrap_or(Value::Null),
                chapter_ref
                    .map(|c| Value::Text(c.to_string()))
                    .unwrap_or(Value::Null),
                Value::Text(visibility.to_string()),
            ],
        )
        .expect("seed raw arc row");
}

fn report_has(report: &serious_tavern::ids::DanglingReport, raw: &str, status: RefStatus) -> bool {
    report
        .entries
        .iter()
        .any(|e| e.id.as_str() == raw && e.status == status)
}

// --- area 1: CRUD + order round-trips (D7 CRUD/order) ----------------------------

#[test]
fn create_get_roundtrip_preserves_order_and_dups() {
    let tmp = TempStore::new("roundtrip");
    let store = tmp.create();
    scope_fixture(&store);
    seed_char(&store, "char.npc.alia");
    seed_org(&store, "org.faction.lantern", "Lantern");
    seed_event(&store, "event.main.torch-run");

    // Ordered arrays WITH duplicates: order and dups must survive the
    // round-trip exactly (§5.1: arrays are ordered; lists, not sets).
    let stakes = [
        id("char.npc.alia"),
        id("org.faction.lantern"),
        id("scope.region.theland"),
        id("char.npc.alia"),
    ];
    let participants = [id("char.npc.alia"), id("char.npc.alia")];
    let linked = [
        LinkedEventRef::Event(id("event.main.torch-run")),
        LinkedEventRef::Chronicle {
            pass_id: "pass-a".to_string(),
            step_seq: 0,
        },
        LinkedEventRef::Event(id("event.main.torch-run")),
    ];
    chronicle::append(&store, &rec("pass-a", 0, 1, "town", "greet"))
        .expect("seed chronicle record");

    let created = create_arc(
        &store,
        &id("arc.main.kindling"),
        &ArcStatus::Active,
        &stakes,
        &participants,
        &linked,
        Some(&id("scope.region.theland")),
        Some(&id("chapter.act.one")),
        Visibility::Player,
    )
    .expect("create arc");
    // The create surface returns the record verbatim.
    assert_eq!(created.id.as_str(), "arc.main.kindling");
    assert_eq!(created.status, ArcStatus::Active);

    let loaded = get_arc(&store, &id("arc.main.kindling"), None)
        .expect("get arc")
        .expect("arc row present");
    assert_eq!(loaded.stakes, stakes);
    assert_eq!(loaded.participants, participants);
    assert_eq!(loaded.linked_events, linked);
    assert_eq!(loaded.scope_anchor, Some(id("scope.region.theland")));
    assert_eq!(loaded.chapter_ref, Some(id("chapter.act.one")));
    assert_eq!(loaded.visibility, Visibility::Player);
}

#[test]
fn empty_store_get_and_list_are_empty() {
    let tmp = TempStore::new("empty-store");
    let store = tmp.create();

    assert_eq!(
        get_arc(&store, &id("arc.main.nobody"), None).expect("get"),
        None
    );
    assert!(list_arcs(&store, None).expect("list").is_empty());
    assert!(
        list_arcs(&store, Some(Visibility::Player))
            .expect("list player")
            .is_empty()
    );
}

#[test]
fn list_orders_by_arc_id_deterministically() {
    let tmp = TempStore::new("list-order");
    let store = tmp.create();
    scope_fixture(&store); // stake liveness fixture BEFORE the creates.

    for raw in ["arc.main.zephyr", "arc.main.alpha", "arc.main.middling"] {
        create_arc(
            &store,
            &id(raw),
            &ArcStatus::Proposed,
            &[id("scope.region.theland")],
            &[],
            &[],
            None,
            None,
            Visibility::Player,
        )
        .expect("create arc");
    }

    let listed = list_arcs(&store, None).expect("list");
    let order: Vec<&str> = listed.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(
        order,
        ["arc.main.alpha", "arc.main.middling", "arc.main.zephyr"]
    );
}

#[test]
fn unknown_get_is_none_not_error() {
    let tmp = TempStore::new("unknown-get");
    let store = tmp.create();

    assert_eq!(
        get_arc(&store, &id("arc.main.nobody"), None).expect("get"),
        None
    );
    assert_eq!(
        get_arc(&store, &id("arc.main.nobody"), Some(Visibility::Player)).expect("get"),
        None
    );
}

// --- area 2: create rejections (D7 create rejections) -----------------------------

#[test]
fn reject_non_arc_domain_id() {
    let tmp = TempStore::new("bad-arc-id");
    let store = tmp.create();

    let err = create_arc(
        &store,
        &id("char.npc.alia"),
        &ArcStatus::Active,
        &[id("scope.region.theland")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect_err("non-arc domain refuses");
    assert!(matches!(err, ArcError::BadArcId { raw } if raw == "char.npc.alia"));
}

#[test]
fn reject_empty_stakes() {
    let tmp = TempStore::new("empty-stakes");
    let store = tmp.create();

    let err = create_arc(
        &store,
        &id("arc.main.prose-only"),
        &ArcStatus::Proposed,
        &[],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect_err("empty stakes refuse");
    assert!(matches!(err, ArcError::EmptyStakes));
}

#[test]
fn reject_bad_stake_domain() {
    let tmp = TempStore::new("bad-stake");
    let store = tmp.create();

    // `lore.*` is not a stake domain (§5.1: scope/org/char/pred).
    let err = create_arc(
        &store,
        &id("arc.main.bad"),
        &ArcStatus::Proposed,
        &[id("lore.book.tome")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect_err("lore stake refuses");
    assert!(matches!(err, ArcError::BadStakeRef { raw } if raw == "lore.book.tome"));
}

#[test]
fn reject_unknown_live_refs() {
    let tmp = TempStore::new("unknown-live-ref");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");

    // Unknown char stake: grammar-valid, liveness dead.
    let err = create_arc(
        &store,
        &id("arc.main.dead-stake"),
        &ArcStatus::Proposed,
        &[id("char.npc.ghost")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect_err("dead stake refuses");
    assert!(matches!(err, ArcError::UnknownStakeRef { id, raw }
        if id == "arc.main.dead-stake" && raw == "char.npc.ghost"));

    // Unknown org participant: same class via the participant gate.
    let err = create_arc(
        &store,
        &id("arc.main.dead-part"),
        &ArcStatus::Proposed,
        &[id("char.npc.alia")],
        &[id("org.faction.ghost")],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect_err("dead participant refuses");
    assert!(matches!(err, ArcError::UnknownParticipantRef { id, raw }
        if id == "arc.main.dead-part" && raw == "org.faction.ghost"));
}

#[test]
fn reject_unknown_event_beat_accept_live_one() {
    let tmp = TempStore::new("event-beat");
    let store = tmp.create();
    scope_fixture(&store);

    let err = create_arc(
        &store,
        &id("arc.main.no-beat"),
        &ArcStatus::Proposed,
        &[id("scope.region.theland")],
        &[],
        &[LinkedEventRef::Event(id("event.main.gone"))],
        None,
        None,
        Visibility::Player,
    )
    .expect_err("unknown beat refuses");
    assert!(matches!(err, ArcError::UnknownEventRef { id, raw }
        if id == "arc.main.no-beat" && raw == "event.main.gone"));

    // The same ref once the event row exists: accepted.
    seed_event(&store, "event.main.gone");
    create_arc(
        &store,
        &id("arc.main.with-beat"),
        &ArcStatus::Proposed,
        &[id("scope.region.theland")],
        &[],
        &[LinkedEventRef::Event(id("event.main.gone"))],
        None,
        None,
        Visibility::Player,
    )
    .expect("live beat accepted");
}

#[test]
fn reject_unknown_chronicle_pair_accept_appended_record() {
    let tmp = TempStore::new("chronicle-pair");
    let store = tmp.create();
    scope_fixture(&store); // stake liveness fixture (gate order: stakes first).

    let link = LinkedEventRef::Chronicle {
        pass_id: "pass-x".to_string(),
        step_seq: 9,
    };
    let err = create_arc(
        &store,
        &id("arc.main.no-record"),
        &ArcStatus::Proposed,
        &[id("scope.region.theland")],
        &[],
        std::slice::from_ref(&link),
        None,
        None,
        Visibility::Player,
    )
    .expect_err("unknown chronicle pair refuses");
    assert!(
        matches!(err, ArcError::UnknownChronicleRef { id, pass_id, step_seq }
        if id == "arc.main.no-record" && pass_id == "pass-x" && step_seq == 9)
    );

    // The pair once the record is appended (chronicle::append seeds it):
    // accepted.
    chronicle::append(&store, &rec("pass-x", 9, 1, "town", "greet"))
        .expect("append chronicle record");
    create_arc(
        &store,
        &id("arc.main.with-record"),
        &ArcStatus::Proposed,
        &[id("scope.region.theland")],
        &[],
        &[link],
        None,
        None,
        Visibility::Player,
    )
    .expect("appended record accepted");
}

#[test]
fn reject_duplicate_arc_id() {
    let tmp = TempStore::new("duplicate-arc");
    let store = tmp.create();
    scope_fixture(&store); // stake liveness fixture.

    create_arc(
        &store,
        &id("arc.main.twice"),
        &ArcStatus::Proposed,
        &[id("scope.region.theland")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("first create");
    let err = create_arc(
        &store,
        &id("arc.main.twice"),
        &ArcStatus::Active,
        &[id("scope.region.theland")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect_err("duplicate refuses");
    // Duplicate ids ride the shared id machinery (D3).
    assert!(matches!(err, ArcError::Id(IdError::DuplicateId { id })
        if id.as_str() == "arc.main.twice"));
}
// --- area 3: chapter seam (grammar-only, 0008-D6) --------------------------------

#[test]
fn chapter_ref_is_grammar_only_seam() {
    let tmp = TempStore::new("chapter-seam");
    let store = tmp.create();
    scope_fixture(&store);

    // A `chapter.*` ref is accepted with NO existence backing anywhere
    // (grammar-only seam, 0008-D6: the chapter system is a later phase).
    let created = create_arc(
        &store,
        &id("arc.main.dangling-chapter"),
        &ArcStatus::Proposed,
        &[id("scope.region.theland")],
        &[],
        &[],
        None,
        Some(&id("chapter.act.one")),
        Visibility::Player,
    )
    .expect("grammar-only chapter ref accepted");
    assert_eq!(created.chapter_ref, Some(id("chapter.act.one")));

    // A non-chapter domain refuses (BadChapterRef).
    let err = create_arc(
        &store,
        &id("arc.main.bad-chapter"),
        &ArcStatus::Proposed,
        &[id("scope.region.theland")],
        &[],
        &[],
        None,
        Some(&id("scope.region.theland")),
        Visibility::Player,
    )
    .expect_err("non-chapter chapter_ref refuses");
    assert!(matches!(err, ArcError::BadChapterRef { raw } if raw == "scope.region.theland"));
}

// --- area 4: visibility-tagged reads (§1.6) ---------------------------------------

#[test]
fn gm_arc_hidden_from_player_audience() {
    let tmp = TempStore::new("gm-hidden");
    let store = tmp.create();
    scope_fixture(&store);
    for (raw, vis) in [
        ("arc.main.secret", Visibility::Gm),
        ("arc.main.open", Visibility::Player),
    ] {
        create_arc(
            &store,
            &id(raw),
            &ArcStatus::Proposed,
            &[id("scope.region.theland")],
            &[],
            &[],
            None,
            None,
            vis,
        )
        .expect("create arc");
    }

    // GM view (audience None) and GM audience both see the gm arc.
    assert!(
        get_arc(&store, &id("arc.main.secret"), None)
            .expect("get")
            .is_some()
    );
    assert!(
        get_arc(&store, &id("arc.main.secret"), Some(Visibility::Gm))
            .expect("get")
            .is_some()
    );
    // Player audience: the layer FILTERS, never deletes — hidden, present.
    assert_eq!(
        get_arc(&store, &id("arc.main.secret"), Some(Visibility::Player)).expect("get"),
        None
    );
    // list mirrors get filtering.
    assert_eq!(list_arcs(&store, None).expect("list gm view").len(), 2);
    assert_eq!(
        list_arcs(&store, Some(Visibility::Gm))
            .expect("list gm")
            .len(),
        2
    );
    let player_view = list_arcs(&store, Some(Visibility::Player)).expect("list player");
    assert_eq!(player_view.len(), 1);
    assert_eq!(player_view[0].id.as_str(), "arc.main.open");
}

#[test]
fn player_arc_visible_to_all_audiences() {
    let tmp = TempStore::new("player-visible");
    let store = tmp.create();
    scope_fixture(&store);
    create_arc(
        &store,
        &id("arc.main.open"),
        &ArcStatus::Proposed,
        &[id("scope.region.theland")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("create arc");

    for audience in [None, Some(Visibility::Gm), Some(Visibility::Player)] {
        assert!(
            get_arc(&store, &id("arc.main.open"), audience)
                .expect("get")
                .is_some(),
            "player-tagged arc visible to {audience:?}"
        );
    }
    assert_eq!(
        list_arcs(&store, Some(Visibility::Player))
            .expect("list")
            .len(),
        1
    );
}

// --- area 5: update surface (gate re-run, patch semantics, frozen status) ----------

#[test]
fn update_reruns_gates_with_named_errors() {
    let tmp = TempStore::new("update-gates");
    let store = tmp.create();
    scope_fixture(&store);
    seed_char(&store, "char.npc.alia");
    let arc_id = id("arc.main.kindling");
    create_arc(
        &store,
        &arc_id,
        &ArcStatus::Proposed,
        &[id("char.npc.alia")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("create arc");

    // Unknown arc refuses (named row refusal).
    let err = update_arc(
        &store,
        &id("arc.main.nobody"),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .expect_err("unknown arc refuses");
    assert!(matches!(err, ArcError::UnknownArc { id } if id == "arc.main.nobody"));

    // Empty stakes refuse (the never-prose-only guard re-runs).
    let err = update_arc(&store, &arc_id, Some(&[]), None, None, None, None, None)
        .expect_err("empty stakes refuse");
    assert!(matches!(err, ArcError::EmptyStakes));

    // Dead char stake refuses.
    let err = update_arc(
        &store,
        &arc_id,
        Some(&[id("char.npc.ghost")]),
        None,
        None,
        None,
        None,
        None,
    )
    .expect_err("dead stake refuses");
    assert!(matches!(err, ArcError::UnknownStakeRef { id, raw }
        if id == "arc.main.kindling" && raw == "char.npc.ghost"));

    // Dead org participant refuses.
    let err = update_arc(
        &store,
        &arc_id,
        None,
        Some(&[id("org.faction.ghost")]),
        None,
        None,
        None,
        None,
    )
    .expect_err("dead participant refuses");
    assert!(
        matches!(err, ArcError::UnknownParticipantRef { raw, .. } if raw == "org.faction.ghost")
    );

    // Dead scope anchor refuses.
    let err = update_arc(
        &store,
        &arc_id,
        None,
        None,
        None,
        Some(Some(&id("scope.region.absent"))),
        None,
        None,
    )
    .expect_err("dead anchor refuses");
    assert!(
        matches!(err, ArcError::UnknownScopeAnchor { raw, .. } if raw == "scope.region.absent")
    );

    // Non-chapter chapter domain refuses.
    let err = update_arc(
        &store,
        &arc_id,
        None,
        None,
        None,
        None,
        Some(Some(&id("scope.region.theland"))),
        None,
    )
    .expect_err("bad chapter domain refuses");
    assert!(matches!(err, ArcError::BadChapterRef { .. }));
}

#[test]
fn update_none_keeps_some_replaces() {
    let tmp = TempStore::new("update-patch");
    let store = tmp.create();
    scope_fixture(&store);
    seed_char(&store, "char.npc.alia");
    seed_org(&store, "org.faction.lantern", "Lantern");
    let arc_id = id("arc.main.kindling");
    create_arc(
        &store,
        &arc_id,
        &ArcStatus::Proposed,
        &[id("char.npc.alia")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("create arc");
    let before = get_arc(&store, &arc_id, None).expect("get").expect("row");

    // All-None patch: nothing changes (keep semantics).
    let untouched =
        update_arc(&store, &arc_id, None, None, None, None, None, None).expect("no-op update");
    assert_eq!(untouched, before);

    // Provided groups replace — order and dups survive.
    let new_stakes = [
        id("org.faction.lantern"),
        id("char.npc.alia"),
        id("org.faction.lantern"),
    ];
    let updated = update_arc(
        &store,
        &arc_id,
        Some(&new_stakes),
        Some(&[id("char.npc.alia")]),
        Some(&[]),
        None,
        None,
        Some(Visibility::Gm),
    )
    .expect("field-group update");
    assert_eq!(updated.stakes, new_stakes);
    assert_eq!(updated.participants, [id("char.npc.alia")]);
    assert_eq!(updated.visibility, Visibility::Gm);

    // None groups still kept after a partial patch.
    assert_eq!(updated.scope_anchor, None);
    assert_eq!(updated.chapter_ref, None);
}

#[test]
fn update_clears_nullable_refs() {
    let tmp = TempStore::new("update-clear");
    let store = tmp.create();
    scope_fixture(&store);

    let arc_id = id("arc.main.anchor-clear");
    create_arc(
        &store,
        &arc_id,
        &ArcStatus::Proposed,
        &[id("scope.region.theland")],
        &[],
        &[],
        Some(&id("scope.region.theland")),
        Some(&id("chapter.act.one")),
        Visibility::Player,
    )
    .expect("create arc");

    // Some(None) CLEARS scope_anchor; chapter_ref (None) keeps.
    let cleared = update_arc(&store, &arc_id, None, None, None, Some(None), None, None)
        .expect("clear anchor");
    assert_eq!(cleared.scope_anchor, None);
    assert_eq!(cleared.chapter_ref, Some(id("chapter.act.one")));

    // Some(Some(id)) sets again (full gate re-run passed: live scope).
    let set = update_arc(
        &store,
        &arc_id,
        None,
        None,
        None,
        Some(Some(&id("scope.region.theland"))),
        None,
        None,
    )
    .expect("set anchor");
    assert_eq!(set.scope_anchor, Some(id("scope.region.theland")));

    // chapter_ref cleared too.
    let cleared2 = update_arc(&store, &arc_id, None, None, None, None, Some(None), None)
        .expect("clear chapter");
    assert_eq!(cleared2.chapter_ref, None);
}

#[test]
fn status_frozen_across_updates() {
    let tmp = TempStore::new("status-frozen");
    let store = tmp.create();
    scope_fixture(&store);
    seed_char(&store, "char.npc.alia");
    let arc_id = id("arc.main.frozen");
    create_arc(
        &store,
        &arc_id,
        &ArcStatus::Active,
        &[id("char.npc.alia")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("create arc");

    // Update EVERY mutable group — status has no parameter (D2) and the
    // column must come back untouched.
    let updated = update_arc(
        &store,
        &arc_id,
        Some(&[id("scope.region.theland")]),
        Some(&[id("char.npc.alia")]),
        Some(&[]),
        Some(Some(&id("scope.region.theland"))),
        Some(None),
        Some(Visibility::Gm),
    )
    .expect("full update");
    assert_eq!(updated.status, ArcStatus::Active);

    // And the stored column agrees on a fresh read.
    let reloaded = get_arc(&store, &arc_id, None).expect("get").expect("row");
    assert_eq!(reloaded.status, ArcStatus::Active);
    assert_eq!(reloaded.visibility, Visibility::Gm);
}
// --- area 6: retirement (hard DELETE + tombstone, §1.8) ------------------------------

#[test]
fn retire_removes_row_and_mints_tombstone() {
    let tmp = TempStore::new("retire");
    let store = tmp.create();
    scope_fixture(&store);
    let arc_id = id("arc.main.retired");
    create_arc(
        &store,
        &arc_id,
        &ArcStatus::Proposed,
        &[id("scope.region.theland")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("create arc");

    retire_arc(&store, &arc_id).expect("retire arc");
    assert_eq!(get_arc(&store, &arc_id, None).expect("get"), None);
    assert!(list_arcs(&store, None).expect("list").is_empty());
    // The tombstone is minted: the shared index classifies the id as
    // Retired (never Missing) — retirement, not deletion (§1.8).
    let tombstoned = tombstone::index(&store).expect("tombstone index");
    assert!(tombstoned.contains(&arc_id));
}

#[test]
fn retire_unknown_id_errors_without_tombstone() {
    let tmp = TempStore::new("retire-unknown");
    let store = tmp.create();

    let err = retire_arc(&store, &id("arc.main.nobody")).expect_err("unknown refuses");
    assert!(matches!(err, ArcError::UnknownArc { id } if id == "arc.main.nobody"));
    // NO tombstone minted — otherwise a ref to a never-existent id
    // would misclassify Retired instead of Missing (§1.2).
    assert!(tombstone::index(&store).expect("index").is_empty());
}

// --- area 7: two-pass dangling report (§1.2, D5) --------------------------------------

#[test]
fn dangling_reports_missing_refs() {
    let tmp = TempStore::new("dangling-missing");
    let store = tmp.create();
    // Raw row with dangling refs in every gated slot (seed_dangling_row
    // precedent — bypasses the write gates so the refs dangle).
    seed_raw_arc(
        &store,
        "arc.main.dangling",
        "active",
        r#"["char.npc.ghost","org.faction.gone","scope.region.absent"]"#,
        r#"["char.npc.wraith"]"#,
        r#"[{"kind":"event","id":"event.main.gone"}]"#,
        Some("scope.region.absent"),
        None,
        "player",
    );
    let report = dangling_report(&store).expect("report");
    for raw in [
        "char.npc.ghost",
        "char.npc.wraith",
        "org.faction.gone",
        "scope.region.absent",
        "event.main.gone",
    ] {
        assert!(
            report_has(&report, raw, RefStatus::Missing),
            "{raw} reported Missing"
        );
    }
}

#[test]
fn dangling_retired_ref_is_not_missing() {
    let tmp = TempStore::new("dangling-retired");
    let store = tmp.create();
    seed_char(&store, "char.npc.alia");
    retire_character(&store, &id("char.npc.alia"), "test retirement").expect("retire character");
    // Raw arc referencing the retired char.
    seed_raw_arc(
        &store,
        "arc.main.retired-ref",
        "active",
        r#"["char.npc.alia"]"#,
        "[]",
        "[]",
        None,
        None,
        "player",
    );
    let report = dangling_report(&store).expect("report");
    // Retired != Missing: the tombstone wins over the empty row set.
    assert!(report_has(&report, "char.npc.alia", RefStatus::Retired));
    assert!(!report_has(&report, "char.npc.alia", RefStatus::Missing));
}

#[test]
fn dangling_excludes_chapter_and_pred_refs_nonvacuously() {
    let tmp = TempStore::new("dangling-exclusions");
    let store = tmp.create();
    // One fixture carrying EVERY exclusion class plus a genuinely
    // dangling char ref, proving the exclusions are not vacuous.
    seed_raw_arc(
        &store,
        "arc.main.excluded",
        "active",
        r#"["pred.skill.smithing","char.npc.ghost"]"#,
        "[]",
        r#"[{"kind":"chronicle","pass_id":"pass-z","step_seq":9},{"kind":"event","id":"event.main.gone"}]"#,
        None,
        Some("chapter.act.missing"),
        "player",
    );
    let report = dangling_report(&store).expect("report");
    // Exactly the two genuinely-dangling EntityId refs are reported...
    assert_eq!(report.entries.len(), 2);
    assert!(report_has(&report, "char.npc.ghost", RefStatus::Missing));
    assert!(report_has(&report, "event.main.gone", RefStatus::Missing));
    // ...and NO chapter.* (0008-D6), pred.* (T5), or chronicle-pair
    // (write-gated; not EntityId-shaped) entries.
    for entry in &report.entries {
        let raw = entry.id.as_str();
        assert!(!raw.starts_with("chapter."), "chapter refs excluded: {raw}");
        assert!(!raw.starts_with("pred."), "pred refs excluded: {raw}");
    }
}

// --- area 8: corrupt rows refuse loudly ------------------------------------------------

#[test]
fn corrupt_rows_refuse_loudly() {
    let tmp = TempStore::new("corrupt-rows");
    let store = tmp.create();

    // 1. Non-JSON stakes.
    seed_raw_arc(
        &store,
        "arc.main.bad-stakes",
        "active",
        "not-json",
        "[]",
        "[]",
        None,
        None,
        "player",
    );
    let err = get_arc(&store, &id("arc.main.bad-stakes"), None).expect_err("corrupt stakes refuse");
    assert!(matches!(err, ArcError::BadStakeRef { raw } if raw == "not-json"));

    // 2. Unknown visibility TEXT.
    seed_raw_arc(
        &store,
        "arc.main.bad-vis",
        "active",
        "[]",
        "[]",
        "[]",
        None,
        None,
        "everyone",
    );
    let err =
        get_arc(&store, &id("arc.main.bad-vis"), None).expect_err("corrupt visibility refuses");
    assert!(matches!(err, ArcError::BadVisibility { raw } if raw == "everyone"));

    // 3. Non-char/org participant (scope.* where only char/org allowed).
    seed_raw_arc(
        &store,
        "arc.main.bad-part",
        "active",
        "[]",
        r#"["scope.region.theland"]"#,
        "[]",
        None,
        None,
        "player",
    );
    let err =
        get_arc(&store, &id("arc.main.bad-part"), None).expect_err("corrupt participant refuses");
    assert!(matches!(err, ArcError::BadParticipantRef { .. }));

    // 4. Unknown linked-event kind.
    seed_raw_arc(
        &store,
        "arc.main.bad-kind",
        "active",
        "[]",
        "[]",
        r#"[{"kind":"quest","id":"event.main.x"}]"#,
        None,
        None,
        "player",
    );
    let err =
        get_arc(&store, &id("arc.main.bad-kind"), None).expect_err("corrupt linked event refuses");
    assert!(matches!(err, ArcError::BadLinkedEvent { .. }));

    // list_arcs refuses loudly too (it parses every row).
    assert!(list_arcs(&store, None).is_err());
}
