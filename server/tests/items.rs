//! T5 integration suite (§4.4 items, task 0007): catalog CRUD +
//! immutability guard, owned CRUD + mutability surface, ref-validation
//! gates (acceptance), owner/scope queries, §3.6 event consistency +
//! orgs stock seam (acceptance), and named rejections incl. corrupt-row
//! loud refusals. Every error path is a NAMED error.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;

use serious_tavern::calendar::Date;
use serious_tavern::characters::{
    Provenance as CharProvenance, create_character, retire_character,
};
use serious_tavern::ids::{EntityId, IdError, RefStatus};
use serious_tavern::items::{
    ItemError, OwnedItem, Provenance, create_catalog_item, create_owned_item, ensure_tables,
    get_catalog_item, get_owned, list_catalog_items, list_owned_by_owner, list_owned_by_scope,
    list_owned_items, retire_catalog_item, retire_owned_item, update_catalog_item,
    update_owned_item,
};
use serious_tavern::orgs::{
    CohesionInputs, OrgError, OrgStructure, Provenance as OrgProvenance, StockItem, create_org,
    dangling_report as org_dangling_report, get_org, update_org,
};
use serious_tavern::reputation::create_rep;
use serious_tavern::store::{
    EventError, EventRecord, ResourceReq, Store, create_event,
    dangling_report as event_dangling_report, get_event, update_event,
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
            "st-items-{}-{}-{}.doltlite",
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

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid items-suite id")
}

/// Day-number helper: grammar-valid dates only in tests.
fn day(n: i64) -> Date {
    Date::try_from_day_number(n).expect("valid day number")
}

/// Scope fixture: one region kind + two instances (owner scope anchor +
/// a second live instance for scope-move coverage).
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

/// Seed one campaign character (owner fixture — `owner_id` gates to
/// LIVE character rows at write).
fn seed_char(store: &Store, raw: &str, label: &str) -> EntityId {
    let cid = id(raw);
    create_character(
        store,
        &cid,
        "npc",
        CharProvenance::Campaign,
        None,
        label,
        &json!({ "basics": { "name": label } }),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
    cid
}

/// Seed one campaign-native catalog entry (mutable — the default test
/// fixture; `Baseline` immutability is exercised explicitly in area 1).
fn seed_catalog(store: &Store, raw: &str) {
    create_catalog_item(
        store,
        &id(raw),
        Provenance::Campaign,
        &format!("Item {raw}"),
        "Test fixture item.",
        "fixtures",
        None,
        &json!({}),
    )
    .expect("seed catalog item");
}

/// Seed one live org (org-owner fixture — `owner_id` gates to LIVE
/// org rows at write; cohesion stock refs gate to live catalog rows,
/// so the fixture keeps stock empty).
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

/// Canonical event record builder: a proposed, player-facing event
/// anchored at `scope.region.theland` (tests override only what they
/// exercise).
fn ev(record_id: &str, scheduled: i64) -> EventRecord {
    EventRecord {
        event_id: id(record_id),
        scope_anchor: id("scope.region.theland"),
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

// --- area 1: catalog CRUD + immutability guard (D5.1) --------------------------

#[test]
fn catalog_crud_roundtrip_immutability_and_retirement() {
    let tmp = TempStore::new("catalog-crud");
    let store = tmp.create();

    // ensure_tables is idempotent (store open already ran it; re-running
    // is a no-op — CREATE TABLE IF NOT EXISTS).
    ensure_tables(&store).expect("ensure_tables first run");
    ensure_tables(&store).expect("ensure_tables second run (idempotent)");

    // Create a BASELINE entry + a campaign-native entry; provenance is
    // exact on read-back (every field round-trips).
    create_catalog_item(
        &store,
        &id("item.catalog.iron-sword"),
        Provenance::Baseline,
        "Iron sword",
        "Standard baseline blade.",
        "weapons",
        Some(&id("resclass.trade.steel")),
        &json!({ "weight": 4, "tags": ["blade", "metal"] }),
    )
    .expect("create baseline catalog item");
    create_catalog_item(
        &store,
        &id("item.catalog.rope"),
        Provenance::Campaign,
        "Rope",
        "Coiled hemp rope.",
        "adventuring",
        None,
        &json!({ "weight": 2 }),
    )
    .expect("create campaign catalog item");

    let baseline = get_catalog_item(&store, &id("item.catalog.iron-sword"))
        .expect("get")
        .expect("baseline row present");
    assert_eq!(baseline.catalog_id, id("item.catalog.iron-sword"));
    assert_eq!(baseline.name, "Iron sword");
    assert_eq!(baseline.description, "Standard baseline blade.");
    assert_eq!(baseline.category, "weapons");
    assert_eq!(
        baseline.resclass_ref,
        Some(id("resclass.trade.steel")),
        "resclass_ref round-trips"
    );
    assert_eq!(
        baseline.properties,
        json!({ "weight": 4, "tags": ["blade", "metal"] }),
        "properties round-trip verbatim"
    );
    assert_eq!(baseline.provenance, Provenance::Baseline);

    let campaign = get_catalog_item(&store, &id("item.catalog.rope"))
        .expect("get")
        .expect("campaign row present");
    assert_eq!(campaign.provenance, Provenance::Campaign);
    assert_eq!(campaign.resclass_ref, None, "NULL resclass stays NULL");

    // List is ordered by id (deterministic): iron-sword < rope.
    let listed = list_catalog_items(&store).expect("list");
    let ids: Vec<String> = listed
        .iter()
        .map(|item| item.catalog_id.as_str().to_string())
        .collect();
    assert_eq!(
        ids,
        vec![
            "item.catalog.iron-sword".to_string(),
            "item.catalog.rope".to_string()
        ],
        "list ORDER BY catalog_id"
    );

    // Absent id = Ok(None) (not an error).
    assert!(
        get_catalog_item(&store, &id("item.catalog.nowhere"))
            .expect("get absent")
            .is_none()
    );

    // Baseline rows refuse updates (ImmutableBaseline — content, not
    // records; orgs fetch_mutable precedent).
    assert!(matches!(
        update_catalog_item(
            &store,
            &id("item.catalog.iron-sword"),
            Some("Edited"),
            None,
            None,
            None,
            None,
        ),
        Err(ItemError::ImmutableBaseline { .. })
    ));

    // Campaign-native rows: mutable fields round-trip; `None` patches
    // leave columns UNCHANGED (COALESCE contract — never "set to NULL").
    update_catalog_item(
        &store,
        &id("item.catalog.rope"),
        Some("Hemp rope"),
        None,
        None,
        Some(&id("resclass.trade.fiber")),
        Some(&json!({ "weight": 3 })),
    )
    .expect("update campaign item");
    let edited = get_catalog_item(&store, &id("item.catalog.rope"))
        .expect("get")
        .expect("row present");
    assert_eq!(edited.name, "Hemp rope");
    assert_eq!(
        edited.description, "Coiled hemp rope.",
        "None patch leaves description unchanged"
    );
    assert_eq!(
        edited.category, "adventuring",
        "None patch leaves category unchanged"
    );
    assert_eq!(
        edited.resclass_ref,
        Some(id("resclass.trade.fiber")),
        "Some patch replaces resclass_ref"
    );
    assert_eq!(edited.properties, json!({ "weight": 3 }));

    // All-None update = named NoChange (not a silent no-op).
    assert!(matches!(
        update_catalog_item(
            &store,
            &id("item.catalog.rope"),
            None,
            None,
            None,
            None,
            None,
        ),
        Err(ItemError::NoChange { .. })
    ));
    // Empty-name update re-gates (named EmptyName).
    assert!(matches!(
        update_catalog_item(
            &store,
            &id("item.catalog.rope"),
            Some(""),
            None,
            None,
            None,
            None
        ),
        Err(ItemError::EmptyName { .. })
    ));

    // Unknown catalog id refuses on update with the named
    // UnknownCatalogItem (fetch_mutable_catalog guard — never a silent
    // zero-row UPDATE).
    assert!(matches!(
        update_catalog_item(
            &store,
            &id("item.catalog.nowhere"),
            Some("ghost"),
            None,
            None,
            None,
            None
        ),
        Err(ItemError::UnknownCatalogItem { .. })
    ));

    // Retire: hard DELETE + tombstone carrying the reason.
    retire_catalog_item(&store, &id("item.catalog.rope"), "frayed out").expect("retire");
    assert!(
        get_catalog_item(&store, &id("item.catalog.rope"))
            .expect("get after retire")
            .is_none(),
        "retire is a hard delete"
    );
    assert_eq!(
        tombstone::get(&store, &id("item.catalog.rope"))
            .expect("tombstone get")
            .as_deref(),
        Some("frayed out"),
        "tombstone carries the retire reason"
    );

    // Retire unknown id: named refusal, NO tombstone minted (otherwise
    // a never-existed ref would misclassify Retired instead of Missing).
    assert!(matches!(
        retire_catalog_item(&store, &id("item.catalog.nowhere"), "ghost"),
        Err(ItemError::UnknownCatalogItem { .. })
    ));
    assert!(
        tombstone::get(&store, &id("item.catalog.nowhere"))
            .expect("tombstone get")
            .is_none(),
        "unknown retire mints no tombstone"
    );
}

// --- area 2: owned CRUD + mutability surface (D5.2) -----------------------------

#[test]
fn owned_crud_roundtrip_and_mutable_surface() {
    let tmp = TempStore::new("owned-crud");
    let store = tmp.create();
    scope_fixture(&store);
    seed_catalog(&store, "item.catalog.ration");
    let alice = seed_char(&store, "char.npc.alice", "Alice");

    // Create with catalog_ref + qty + owner + scope; full round-trip.
    create_owned_item(
        &store,
        &id("item.owned.alice-ration"),
        &id("item.catalog.ration"),
        3,
        &alice,
        Some(&id("scope.region.theland")),
    )
    .expect("create owned item");
    let loaded = get_owned(&store, &id("item.owned.alice-ration"))
        .expect("get")
        .expect("row present");
    assert_eq!(loaded.owned_id, id("item.owned.alice-ration"));
    assert_eq!(loaded.catalog_ref, id("item.catalog.ration"));
    assert_eq!(loaded.qty, 3);
    assert_eq!(loaded.owner_id, alice);
    assert_eq!(loaded.scope_ref, Some(id("scope.region.theland")));

    // qty = 0 is VALID data (an empty stack, §4.4/D1).
    create_owned_item(
        &store,
        &id("item.owned.alice-empty"),
        &id("item.catalog.ration"),
        0,
        &alice,
        None,
    )
    .expect("qty 0 accepted");
    let empty = get_owned(&store, &id("item.owned.alice-empty"))
        .expect("get")
        .expect("row present");
    assert_eq!(empty.qty, 0);
    assert_eq!(empty.scope_ref, None, "NULL scope stays NULL");

    // Negative qty refuses (named).
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.alice-badqty"),
            &id("item.catalog.ration"),
            -1,
            &alice,
            None,
        ),
        Err(ItemError::BadQty { .. })
    ));

    // Update mutates qty + scope_ref ONLY — the API shape (no
    // catalog_ref/owner_id parameters) proves immutability; the read-
    // back pins that they are unchanged.
    update_owned_item(
        &store,
        &id("item.owned.alice-ration"),
        Some(7),
        Some(&id("scope.region.marches")),
    )
    .expect("update owned item");
    let moved = get_owned(&store, &id("item.owned.alice-ration"))
        .expect("get")
        .expect("row present");
    assert_eq!(moved.qty, 7, "qty is campaign-mutable");
    assert_eq!(
        moved.scope_ref,
        Some(id("scope.region.marches")),
        "scope_ref (location) is campaign-mutable"
    );
    assert_eq!(
        moved.catalog_ref,
        id("item.catalog.ration"),
        "catalog_ref is IMMUTABLE after create"
    );
    assert_eq!(moved.owner_id, alice, "owner_id is IMMUTABLE after create");

    // None patch leaves columns unchanged (COALESCE contract).
    update_owned_item(&store, &id("item.owned.alice-ration"), None, None)
        .expect_err("all-None is a named refusal");
    assert!(matches!(
        update_owned_item(&store, &id("item.owned.alice-ration"), None, None),
        Err(ItemError::NoChange { .. })
    ));
    update_owned_item(&store, &id("item.owned.alice-ration"), Some(9), None)
        .expect("qty-only update");
    let qty_only = get_owned(&store, &id("item.owned.alice-ration"))
        .expect("get")
        .expect("row present");
    assert_eq!(qty_only.qty, 9);
    assert_eq!(
        qty_only.scope_ref,
        Some(id("scope.region.marches")),
        "None patch leaves scope_ref unchanged"
    );

    // Changed fields re-gate BEFORE the write: negative qty + dead scope.
    assert!(matches!(
        update_owned_item(&store, &id("item.owned.alice-ration"), Some(-2), None),
        Err(ItemError::BadQty { .. })
    ));
    assert!(matches!(
        update_owned_item(
            &store,
            &id("item.owned.alice-ration"),
            None,
            Some(&id("scope.region.nowhere"))
        ),
        Err(ItemError::UnknownScopeRef { .. })
    ));

    // Unknown owned id: named on every path, absent on read.
    assert!(
        get_owned(&store, &id("item.owned.nowhere"))
            .expect("get absent")
            .is_none()
    );
    assert!(matches!(
        update_owned_item(&store, &id("item.owned.nowhere"), Some(1), None),
        Err(ItemError::UnknownOwnedItem { .. })
    ));
    assert!(matches!(
        retire_owned_item(&store, &id("item.owned.nowhere"), "ghost"),
        Err(ItemError::UnknownOwnedItem { .. })
    ));
    assert!(
        tombstone::get(&store, &id("item.owned.nowhere"))
            .expect("tombstone get")
            .is_none(),
        "unknown owned retire mints no tombstone"
    );

    // Retire owned: hard delete + tombstone reason (same contract as
    // catalog retirement).
    retire_owned_item(&store, &id("item.owned.alice-empty"), "eaten").expect("retire owned");
    assert!(
        get_owned(&store, &id("item.owned.alice-empty"))
            .expect("get after retire")
            .is_none()
    );
    assert_eq!(
        tombstone::get(&store, &id("item.owned.alice-empty"))
            .expect("tombstone get")
            .as_deref(),
        Some("eaten")
    );

    // List surface: ordered by owned_id, all rows present.
    let listed = list_owned_items(&store).expect("list owned");
    let listed_ids: Vec<String> = listed
        .iter()
        .map(|item| item.owned_id.as_str().to_string())
        .collect();
    assert_eq!(listed_ids, vec!["item.owned.alice-ration".to_string()]);
}

// --- area 2b: owned create chain order (D2a deterministic chain) ------------------

/// The D2a create_owned chain is deterministic: id checks → duplicate
/// guard → catalog_ref → owner_id → scope_ref → qty. Each adjacent pair
/// is pinned below (events.rs pins its own validation-chain order the
/// same way): a reorder of the gates changes WHICH named error fires.
#[test]
fn owned_create_chain_order_is_deterministic() {
    let tmp = TempStore::new("chain-order");
    let store = tmp.create();
    scope_fixture(&store);
    seed_catalog(&store, "item.catalog.ration");
    let alice = seed_char(&store, "char.npc.alice", "Alice");

    create_owned_item(
        &store,
        &id("item.owned.first"),
        &id("item.catalog.ration"),
        1,
        &alice,
        None,
    )
    .expect("seed first owned");

    // Duplicate guard fires BEFORE the catalog_ref gate: a duplicate id
    // with an otherwise-unknown catalog_ref refuses as DuplicateOwned.
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.first"),
            &id("item.catalog.nowhere"),
            1,
            &alice,
            None,
        ),
        Err(ItemError::DuplicateOwned { .. })
    ));

    // catalog_ref gate fires BEFORE the owner gate.
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.bad-order-1"),
            &id("item.catalog.nowhere"),
            1,
            &id("char.npc.nowhere"),
            None,
        ),
        Err(ItemError::UnknownCatalogRef { .. })
    ));

    // owner gate fires BEFORE the scope_ref gate.
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.bad-order-2"),
            &id("item.catalog.ration"),
            1,
            &id("char.npc.nowhere"),
            Some(&id("scope.region.nowhere")),
        ),
        Err(ItemError::UnknownOwner { .. })
    ));

    // scope_ref gate fires BEFORE the qty gate.
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.bad-order-3"),
            &id("item.catalog.ration"),
            -1,
            &alice,
            Some(&id("scope.region.nowhere")),
        ),
        Err(ItemError::UnknownScopeRef { .. })
    ));
}

// --- area 3: ref validation gates (acceptance, D5.3) -----------------------------

#[test]
fn ref_validation_gates_are_named() {
    let tmp = TempStore::new("ref-gates");
    let store = tmp.create();
    scope_fixture(&store);
    seed_catalog(&store, "item.catalog.ration");
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    seed_org(&store, "org.faction.guild", "The Guild");

    // catalog_ref: unknown id → named UnknownCatalogRef.
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.bad-catalog"),
            &id("item.catalog.nowhere"),
            1,
            &alice,
            None,
        ),
        Err(ItemError::UnknownCatalogRef { .. })
    ));
    // catalog_ref: WRONG PREFIX (item.owned.* as a catalog_ref) — ONE
    // named error for both refusal cases (wrong prefix can never
    // resolve; orgs UnknownArchetype precedent).
    let err = create_owned_item(
        &store,
        &id("item.owned.wrong-prefix"),
        &id("item.owned.alice-self"),
        1,
        &alice,
        None,
    )
    .expect_err("wrong prefix refused");
    match err {
        ItemError::UnknownCatalogRef { id, catalog_ref } => {
            assert_eq!(id, "item.owned.wrong-prefix");
            assert_eq!(catalog_ref, "item.owned.alice-self");
        }
        other => panic!("wrong error: {other:?}"),
    }

    // owner_id: unknown char AND unknown org both → ONE named
    // UnknownOwner (wrong domain can never resolve either).
    let err = create_owned_item(
        &store,
        &id("item.owned.ghost-char"),
        &id("item.catalog.ration"),
        1,
        &id("char.npc.nowhere"),
        None,
    )
    .expect_err("ghost char refused");
    match err {
        ItemError::UnknownOwner { id, owner } => {
            assert_eq!(id, "item.owned.ghost-char");
            assert_eq!(owner, "char.npc.nowhere");
        }
        other => panic!("wrong error: {other:?}"),
    }
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.ghost-org"),
            &id("item.catalog.ration"),
            1,
            &id("org.faction.nowhere"),
            None,
        ),
        Err(ItemError::UnknownOwner { .. })
    ));
    // Non char/org owner domain → same single named error.
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.bad-domain"),
            &id("item.catalog.ration"),
            1,
            &id("event.main.nowhere"),
            None,
        ),
        Err(ItemError::UnknownOwner { .. })
    ));

    // POSITIVE control: live char owner AND live org owner both accept.
    create_owned_item(
        &store,
        &id("item.owned.alice-ration"),
        &id("item.catalog.ration"),
        1,
        &alice,
        None,
    )
    .expect("live char owner accepted");
    create_owned_item(
        &store,
        &id("item.owned.guild-ration"),
        &id("item.catalog.ration"),
        1,
        &id("org.faction.guild"),
        None,
    )
    .expect("live org owner accepted");

    // scope_ref: wrong domain → BadScopeRef; unknown instance →
    // UnknownScopeRef; live instance → accepted.
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.bad-scope"),
            &id("item.catalog.ration"),
            1,
            &alice,
            Some(&alice),
        ),
        Err(ItemError::BadScopeRef { .. })
    ));
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.unknown-scope"),
            &id("item.catalog.ration"),
            1,
            &alice,
            Some(&id("scope.region.nowhere")),
        ),
        Err(ItemError::UnknownScopeRef { .. })
    ));
    create_owned_item(
        &store,
        &id("item.owned.marches-ration"),
        &id("item.catalog.ration"),
        1,
        &alice,
        Some(&id("scope.region.marches")),
    )
    .expect("live scope accepted");

    // resclass_ref (grammar-only seam): an UNKNOWN `resclass.*` id is
    // ACCEPTED (no record table at T5 — like `pred`), but a
    // non-resclass domain refuses with the named BadResclassRef.
    create_catalog_item(
        &store,
        &id("item.catalog.seamed"),
        Provenance::Campaign,
        "Seamed",
        "Resclass-seam fixture.",
        "fixtures",
        Some(&id("resclass.trade.timber")),
        &json!({}),
    )
    .expect("unknown resclass.* ref accepted (grammar-only seam)");
    assert!(matches!(
        create_catalog_item(
            &store,
            &id("item.catalog.bad-resclass"),
            Provenance::Campaign,
            "Bad resclass",
            "",
            "fixtures",
            Some(&id("char.npc.alice")),
            &json!({}),
        ),
        Err(ItemError::BadResclassRef { .. })
    ));
    // The same gate runs on the update path.
    assert!(matches!(
        update_catalog_item(
            &store,
            &id("item.catalog.seamed"),
            None,
            None,
            None,
            Some(&id("pred.check.attack-roll")),
            None,
        ),
        Err(ItemError::BadResclassRef { .. })
    ));
}

// --- area 4: owner/scope queries (D5.4, T10 prep) -------------------------------

#[test]
fn owner_and_scope_queries_are_exact_and_ordered() {
    let tmp = TempStore::new("queries");
    let store = tmp.create();
    scope_fixture(&store);
    seed_catalog(&store, "item.catalog.ration");
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    seed_org(&store, "org.faction.guild", "The Guild");

    // Created in NON-sorted order on purpose — every list surface must
    // answer ORDER BY id deterministically.
    create_owned_item(
        &store,
        &id("item.owned.zulu"),
        &id("item.catalog.ration"),
        1,
        &alice,
        Some(&id("scope.region.theland")),
    )
    .expect("seed zulu");
    create_owned_item(
        &store,
        &id("item.owned.alpha"),
        &id("item.catalog.ration"),
        2,
        &alice,
        Some(&id("scope.region.theland")),
    )
    .expect("seed alpha");
    create_owned_item(
        &store,
        &id("item.owned.bob-pack"),
        &id("item.catalog.ration"),
        3,
        &bob,
        Some(&id("scope.region.marches")),
    )
    .expect("seed bob-pack");
    create_owned_item(
        &store,
        &id("item.owned.guild-stock"),
        &id("item.catalog.ration"),
        4,
        &id("org.faction.guild"),
        None,
    )
    .expect("seed guild-stock");
    create_owned_item(
        &store,
        &id("item.owned.alice-loose"),
        &id("item.catalog.ration"),
        5,
        &alice,
        None,
    )
    .expect("seed alice-loose");

    let owned_ids = |items: &[OwnedItem]| -> Vec<String> {
        items
            .iter()
            .map(|item| item.owned_id.as_str().to_string())
            .collect()
    };

    // Owner queries are EXACT matches (char owner, org owner), ordered.
    assert_eq!(
        owned_ids(&list_owned_by_owner(&store, "char.npc.alice").expect("alice query")),
        vec![
            "item.owned.alice-loose".to_string(),
            "item.owned.alpha".to_string(),
            "item.owned.zulu".to_string()
        ],
        "char owner: exact match + ORDER BY owned_id (bytewise: \
         'alice-loose' < 'alpha')"
    );
    assert_eq!(
        owned_ids(&list_owned_by_owner(&store, "char.npc.bob").expect("bob query")),
        vec!["item.owned.bob-pack".to_string()],
        "prefix lookalikes never match"
    );
    assert_eq!(
        owned_ids(&list_owned_by_owner(&store, "org.faction.guild").expect("guild query")),
        vec!["item.owned.guild-stock".to_string()],
        "org owner exact match"
    );
    // Well-formed id with no rows = empty list (not an error); a
    // MALFORMED id string is a named boundary refusal.
    assert!(
        list_owned_by_owner(&store, "char.npc.nowhere")
            .expect("absent owner")
            .is_empty()
    );
    assert!(matches!(
        list_owned_by_owner(&store, "not an id"),
        Err(ItemError::MalformedId { .. })
    ));
    // The same malformed-id boundary guards the scope query.
    assert!(matches!(
        list_owned_by_scope(&store, "not an id"),
        Err(ItemError::MalformedId { .. })
    ));

    // Scope queries are EXACT matches; NULL scope_ref rows NEVER match
    // (SQL equality — "in no scope" is not "in this scope").
    assert_eq!(
        owned_ids(&list_owned_by_scope(&store, "scope.region.theland").expect("theland query")),
        vec![
            "item.owned.alpha".to_string(),
            "item.owned.zulu".to_string()
        ],
        "scope exact match + ORDER BY owned_id"
    );
    assert_eq!(
        owned_ids(&list_owned_by_scope(&store, "scope.region.marches").expect("marches query")),
        vec!["item.owned.bob-pack".to_string()]
    );
    assert!(
        list_owned_by_scope(&store, "scope.region.nowhere")
            .expect("absent scope")
            .is_empty()
    );
}

// --- area 5: §3.6 event consistency (acceptance, D5.5) --------------------------

#[test]
fn event_resource_reqs_consistency_and_retirement_classification() {
    let tmp = TempStore::new("event-seam");
    let store = tmp.create();
    scope_fixture(&store);

    // Seed the full §3.6 fixture: catalog entry X + owned record + a
    // second LIVE catalog entry Y (for the live-absent assertion).
    seed_catalog(&store, "item.catalog.ration");
    seed_catalog(&store, "item.catalog.torch");
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    create_owned_item(
        &store,
        &id("item.owned.alice-ration"),
        &id("item.catalog.ration"),
        2,
        &alice,
        Some(&id("scope.region.theland")),
    )
    .expect("seed owned record");

    // Event with BOTH ref kinds: an item-domain ref (gated) + a
    // bare resclass ref (grammar-only) — create is green.
    let mut record = ev("event.main.provision", 5);
    record.resource_reqs = vec![
        ResourceReq {
            id: id("item.catalog.ration"),
            qty: Some(2),
        },
        ResourceReq {
            id: id("resclass.trade.timber"),
            qty: None,
        },
    ];
    create_event(&store, &record).expect("create event with resource reqs");
    let mut live_ref = ev("event.main.torch-run", 6);
    live_ref.resource_reqs = vec![ResourceReq {
        id: id("item.catalog.torch"),
        qty: Some(1),
    }];
    create_event(&store, &live_ref).expect("create event with live item ref");

    // Resource-req round-trip through the read boundary.
    let loaded = get_event(&store, &id("event.main.provision"))
        .expect("get event")
        .expect("event row present");
    assert_eq!(
        loaded.resource_reqs, record.resource_reqs,
        "resource_reqs round-trip verbatim"
    );

    // qty=0 BadQty regression intact — and it fires EVEN for a live
    // item ref (the qty gate precedes the item-domain gate).
    let mut zero = ev("event.main.zero-qty", 7);
    zero.resource_reqs = vec![ResourceReq {
        id: id("item.catalog.torch"),
        qty: Some(0),
    }];
    assert!(matches!(
        create_event(&store, &zero),
        Err(EventError::BadQty { .. })
    ));

    // Event-id existence semantics unchanged: update requires the row.
    assert!(matches!(
        update_event(&store, &ev("event.main.nowhere", 8)),
        Err(EventError::UnknownEvent { .. })
    ));

    // Retire catalog X → the event dangling report classifies the
    // event's X ref as RETIRED (tombstone beats absence, §1.8); the
    // resclass ref NEVER appears (not item-domain); the live Y ref is
    // absent from the report.
    retire_catalog_item(&store, &id("item.catalog.ration"), "eaten on the road")
        .expect("retire catalog X");

    // Owned records do NOT cascade on catalog retirement (no ref-gating
    // on retire; the row simply keeps its stable ref).
    assert!(
        get_owned(&store, &id("item.owned.alice-ration"))
            .expect("get owned")
            .is_some(),
        "catalog retire does not cascade to owned rows"
    );

    let report = event_dangling_report(&store).expect("event dangling report");
    let status = |raw: &str| {
        report
            .entries
            .iter()
            .find(|e| e.id.as_str() == raw)
            .map(|e| e.status)
    };
    assert_eq!(
        status("item.catalog.ration"),
        Some(RefStatus::Retired),
        "retired catalog ref must classify Retired, never Missing"
    );
    assert_eq!(
        status("resclass.trade.timber"),
        None,
        "resclass refs are outside the item seam — never reported"
    );
    assert_eq!(
        status("item.catalog.torch"),
        None,
        "live item refs are absent from the report"
    );
}

// --- area 5b: §3.6 item write-gate + owned union (D2b flip) -----------------------

/// The write side of the T5 events seam flip: item-domain
/// `resource_reqs` are EXISTENCE-GATED at create AND update (the load-
/// time report in area 5 would have nothing to catch without this), and
/// `live_item_ids` spans BOTH item tables — a live `item.owned.*` ref
/// resolves, and retiring the owned record classifies its refs Retired.
#[test]
fn event_item_refs_are_existence_gated_and_owned_ids_resolve() {
    let tmp = TempStore::new("event-item-gate");
    let store = tmp.create();
    scope_fixture(&store);

    // Fixture: catalog entry + owned record (the owned-union source).
    seed_catalog(&store, "item.catalog.ration");
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    create_owned_item(
        &store,
        &id("item.owned.alice-ration"),
        &id("item.catalog.ration"),
        2,
        &alice,
        None,
    )
    .expect("seed owned record");

    // CREATE gate: an item-domain ref naming NO live row refuses with
    // UnresolvedRefs naming the id (the shared ids gate shape).
    let mut ghost = ev("event.main.ghost-supply", 5);
    ghost.resource_reqs = vec![ResourceReq {
        id: id("item.catalog.nowhere"),
        qty: Some(1),
    }];
    let err = create_event(&store, &ghost).expect_err("ghost item ref refused");
    match err {
        EventError::Id(IdError::UnresolvedRefs { missing }) => {
            assert_eq!(
                missing.iter().map(EntityId::as_str).collect::<Vec<_>>(),
                vec!["item.catalog.nowhere"]
            );
        }
        other => panic!("expected UnresolvedRefs, got {other:?}"),
    }

    // UPDATE path re-gates (same validator, is_update=true): an event
    // updated to demand a ghost item refuses, and the stored event is
    // UNTOUCHED (the gate runs before the write).
    let mut live = ev("event.main.live-supply", 6);
    live.resource_reqs = vec![ResourceReq {
        id: id("item.catalog.ration"),
        qty: Some(1),
    }];
    create_event(&store, &live).expect("live item ref accepted");
    let mut update = ev("event.main.live-supply", 6);
    update.resource_reqs = vec![ResourceReq {
        id: id("item.catalog.nowhere"),
        qty: Some(1),
    }];
    assert!(matches!(
        update_event(&store, &update),
        Err(EventError::Id(IdError::UnresolvedRefs { .. }))
    ));
    let unchanged = get_event(&store, &id("event.main.live-supply"))
        .expect("get")
        .expect("event row present");
    assert_eq!(
        unchanged.resource_reqs, live.resource_reqs,
        "gate ran before the write"
    );

    // OWNED union: an `item.owned.*` resource ref resolves against a
    // LIVE owned row (live_item_ids spans both item tables — "any
    // kind", event.rs live_item_ids doc).
    let mut owned_ref = ev("event.main.owned-supply", 7);
    owned_ref.resource_reqs = vec![ResourceReq {
        id: id("item.owned.alice-ration"),
        qty: Some(1),
    }];
    create_event(&store, &owned_ref).expect("live owned id resolves");

    // Retiring the owned record classifies its refs RETIRED in the
    // dangling report (retired≠missing — the owned half of the report
    // union; catalog-half retirement is pinned in area 5).
    retire_owned_item(&store, &id("item.owned.alice-ration"), "spent").expect("retire owned");
    let report = event_dangling_report(&store).expect("report");
    let status = report
        .entries
        .iter()
        .find(|e| e.id.as_str() == "item.owned.alice-ration")
        .map(|e| e.status);
    assert_eq!(
        status,
        Some(RefStatus::Retired),
        "retired owned id must classify Retired: {}",
        report.render()
    );
}

// --- area 6: orgs stock seam (acceptance, D5.6 — D2c flip) ----------------------

#[test]
fn orgs_stock_refs_gate_roundtrip_and_retire_classification() {
    let tmp = TempStore::new("org-stock-seam");
    let store = tmp.create();
    seed_catalog(&store, "item.catalog.ration");
    // T4 flip: rep refs are LIVENESS-GATED at write — the rep ref
    // riding along below needs a live rep row (holder char + faction
    // org are live rows).
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    create_org(
        &store,
        &id("org.faction.seed"),
        "faction",
        OrgProvenance::Campaign,
        None,
        "Seed",
        "Rep-seed fixture.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs::default(),
        "stable",
    )
    .expect("seed faction org");
    create_rep(
        &store,
        &id("rep.fame.honor"),
        &alice,
        &id("org.faction.seed"),
        Visibility::Player,
    )
    .expect("seed live rep");

    // Unknown stock ref → named refusal (the existence gate landed at
    // T5; grammar + qty still fire FIRST — see tests/orgs.rs).
    let err = create_org(
        &store,
        &id("org.faction.unknown-stock"),
        "faction",
        OrgProvenance::Campaign,
        None,
        "Unknown stock",
        "Refusal fixture.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs {
            stock: vec![StockItem {
                item_ref: id("item.catalog.nowhere"),
                qty: 1,
            }],
            ..Default::default()
        },
        "stable",
    )
    .expect_err("unknown stock ref refused");
    match err {
        OrgError::UnknownStockRef { id, stock_ref } => {
            assert_eq!(id, "org.faction.unknown-stock");
            assert_eq!(stock_ref, "item.catalog.nowhere");
        }
        other => panic!("wrong error: {other:?}"),
    }

    // Live stock ref accepted + round-trips through the read boundary
    // (a rep ref rides along — liveness-gated since the T4 flip, and
    // seeded live above).
    create_org(
        &store,
        &id("org.faction.stocked"),
        "faction",
        OrgProvenance::Campaign,
        None,
        "Stocked",
        "Live-stock fixture.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs {
            stock: vec![StockItem {
                item_ref: id("item.catalog.ration"),
                qty: 4,
            }],
            rep: vec![id("rep.fame.honor")],
            ..Default::default()
        },
        "stable",
    )
    .expect("live stock ref accepted");
    let org = get_org(&store, &id("org.faction.stocked"), None)
        .expect("get org")
        .expect("org row present");
    assert_eq!(
        org.cohesion_inputs.stock,
        vec![StockItem {
            item_ref: id("item.catalog.ration"),
            qty: 4,
        }],
        "stock refs round-trip verbatim"
    );

    // UPDATE path re-gates stock (D2c: gated at org create/UPDATE —
    // update_org runs the same cohesion validator on changed inputs):
    // an unknown stock ref refuses AND the write is atomic (the gate
    // runs before the UPDATE — the stored stock stays unchanged).
    let err = update_org(
        &store,
        &id("org.faction.stocked"),
        None,
        None,
        None,
        None,
        None,
        Some(&CohesionInputs {
            stock: vec![StockItem {
                item_ref: id("item.catalog.nowhere"),
                qty: 1,
            }],
            ..Default::default()
        }),
        None,
    )
    .expect_err("unknown stock on update refused");
    match err {
        OrgError::UnknownStockRef { id, stock_ref } => {
            assert_eq!(id, "org.faction.stocked");
            assert_eq!(stock_ref, "item.catalog.nowhere");
        }
        other => panic!("wrong error: {other:?}"),
    }
    let org = get_org(&store, &id("org.faction.stocked"), None)
        .expect("get")
        .expect("org row present");
    assert_eq!(
        org.cohesion_inputs.stock,
        vec![StockItem {
            item_ref: id("item.catalog.ration"),
            qty: 4,
        }],
        "gate ran before the write — stored stock unchanged"
    );

    // A LIVE stock ref is silent in the org dangling report…
    let report = org_dangling_report(&store).expect("org report");
    assert!(
        report.is_empty(),
        "live stock + live rep leaked: {}",
        report.render()
    );

    // …and a RETIRED catalog entry classifies Retired (never Missing).
    retire_catalog_item(&store, &id("item.catalog.ration"), "melted down")
        .expect("retire catalog item");
    let report = org_dangling_report(&store).expect("org report after retire");
    let status = report
        .entries
        .iter()
        .find(|e| e.id.as_str() == "item.catalog.ration")
        .map(|e| e.status);
    assert_eq!(
        status,
        Some(RefStatus::Retired),
        "retired stock ref misclassified: {:?}",
        report.render()
    );
    assert!(
        !report
            .entries
            .iter()
            .any(|e| e.id.as_str().starts_with("rep.")),
        "live rep ref leaked (liveness-gated since T4, retired refs resolve Retired)"
    );
}

// --- area 7: named rejections + corrupt-row loud refusals (D5.7) -----------------

#[test]
fn named_rejections_and_corrupt_rows_refuse_loudly() {
    let tmp = TempStore::new("named-rejections");
    let store = tmp.create();
    seed_catalog(&store, "item.catalog.ration");
    let alice = seed_char(&store, "char.npc.alice", "Alice");

    // Bad domain on a catalog create (char.* where item.* is required).
    assert!(matches!(
        create_catalog_item(
            &store,
            &id("char.npc.not-item"),
            Provenance::Campaign,
            "Wrong domain",
            "",
            "fixtures",
            None,
            &json!({}),
        ),
        Err(ItemError::BadDomain { .. })
    ));
    // Bad kind prefix on an owned-shaped id (item.foo.* — kind must
    // agree with the table's id-prefix encoding).
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.foo.mismatch"),
            &id("item.catalog.ration"),
            1,
            &alice,
            None,
        ),
        Err(ItemError::BadKind { .. })
    ));
    assert!(matches!(
        create_catalog_item(
            &store,
            &id("item.foo.wrong-table"),
            Provenance::Campaign,
            "Wrong table",
            "",
            "fixtures",
            None,
            &json!({}),
        ),
        Err(ItemError::BadKind { .. })
    ));

    // EmptyName fires FIRST in the create chain (T2 NIT-1 lesson) —
    // even before the domain check.
    assert!(matches!(
        create_catalog_item(
            &store,
            &id("char.npc.empty-name"),
            Provenance::Campaign,
            "",
            "",
            "fixtures",
            None,
            &json!({}),
        ),
        Err(ItemError::EmptyName { .. })
    ));
    assert!(matches!(
        create_catalog_item(
            &store,
            &id("item.catalog.empty-name"),
            Provenance::Campaign,
            "",
            "desc",
            "fixtures",
            None,
            &json!({}),
        ),
        Err(ItemError::EmptyName { .. })
    ));

    // Duplicate guards (named up front, not raw PK collisions).
    assert!(matches!(
        create_catalog_item(
            &store,
            &id("item.catalog.ration"),
            Provenance::Campaign,
            "Duplicate",
            "",
            "fixtures",
            None,
            &json!({}),
        ),
        Err(ItemError::DuplicateCatalog { .. })
    ));
    create_owned_item(
        &store,
        &id("item.owned.dup"),
        &id("item.catalog.ration"),
        1,
        &alice,
        None,
    )
    .expect("first owned create");
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.dup"),
            &id("item.catalog.ration"),
            1,
            &alice,
            None,
        ),
        Err(ItemError::DuplicateOwned { .. })
    ));

    // Corrupt stored rows refuse LOUDLY on read (raw-seed precedent —
    // never silently default). One store per corrupt surface: a bad
    // row poisons every list/read path that touches it.
    let corrupt_props = TempStore::new("corrupt-props");
    let props_store = corrupt_props.create();
    props_store
        .query(
            "INSERT INTO item_catalog \
             (catalog_id, name, description, category, resclass_ref, properties, \
              provenance) \
             VALUES (?, ?, ?, ?, NULL, ?, ?)",
            &[
                Value::Text("item.catalog.corrupt".to_string()),
                Value::Text("Corrupt".to_string()),
                Value::Text(String::new()),
                Value::Text(String::new()),
                Value::Text("not-json".to_string()),
                Value::Text("campaign".to_string()),
            ],
        )
        .expect("raw-seed corrupt properties row");
    assert!(matches!(
        get_catalog_item(&props_store, &id("item.catalog.corrupt")),
        Err(ItemError::BadProperties { raw }) if raw == "not-json"
    ));
    assert!(matches!(
        list_catalog_items(&props_store),
        Err(ItemError::BadProperties { .. })
    ));

    let corrupt_prov = TempStore::new("corrupt-prov");
    let prov_store = corrupt_prov.create();
    prov_store
        .query(
            "INSERT INTO item_catalog \
             (catalog_id, name, description, category, resclass_ref, properties, \
              provenance) \
             VALUES (?, ?, ?, ?, NULL, ?, ?)",
            &[
                Value::Text("item.catalog.bad-prov".to_string()),
                Value::Text("Bad provenance".to_string()),
                Value::Text(String::new()),
                Value::Text(String::new()),
                Value::Text("{}".to_string()),
                Value::Text("mixin".to_string()),
            ],
        )
        .expect("raw-seed corrupt provenance row");
    assert!(matches!(
        get_catalog_item(&prov_store, &id("item.catalog.bad-prov")),
        Err(ItemError::BadProvenance { raw }) if raw == "mixin"
    ));

    // A retired character stays a dead owner: the owned row survives
    // (no cascade) but re-creating for that owner refuses — the gate
    // checks LIVENESS, not row existence.
    retire_character(&store, &alice, "retired for the owner-gate check").expect("retire char");
    assert!(matches!(
        create_owned_item(
            &store,
            &id("item.owned.dead-owner"),
            &id("item.catalog.ration"),
            1,
            &alice,
            None,
        ),
        Err(ItemError::UnknownOwner { .. })
    ));
}
