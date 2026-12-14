//! T4 integration suite (§4.3, task 0007): org CRUD + membership
//! ordering + cohesion level round-trip (acceptance items), orgs as
//! edge endpoints (acceptance item; org endpoint write-gate D2), named
//! rejections, and the two-pass org dangling report (retired ≠ missing;
//! stock refs resolve against the item catalog since T5, rep seam
//! EXCLUDED). Every error path is a NAMED error.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;

use serious_tavern::beliefs::{BeliefStance, BeliefSubject, create_belief};
use serious_tavern::calendar::Date;
use serious_tavern::characters::{
    Provenance as CharProvenance, create_character, retire_character,
};
use serious_tavern::edges::{
    EdgeError, create_edge, dangling_report as edge_dangling_report, get_edge,
};
use serious_tavern::ids::{EntityId, RefStatus};
use serious_tavern::orgs::{
    CohesionInputs, CohesionPressure, OrgError, OrgStructure, Provenance, StockItem, create_org,
    dangling_report, ensure_tables, get_org, list_orgs, retire_org, update_org,
};
use serious_tavern::reputation::{create_rep, retire_rep};
use serious_tavern::store::{EventRecord, Store, create_event};
use serious_tavern::tombstone;
use serious_tavern::visibility::Visibility;

// --- fixtures ------------------------------------------------------------------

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
            "st-orgs-{}-{}-{}.doltlite",
            std::process::id(),
            n,
            label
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
    EntityId::parse(raw).expect("valid org-suite id")
}

/// Seed one campaign character (member/endpoint fixture — membership and
/// structure refs gate to LIVE characters at write, so every char ref
/// needs a live row).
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

/// Scope fixture: one region kind + two instances (the canonical anchor
/// plus a second live instance for pressure-scope coverage).
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("scope kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("scope instance");
    store
        .declare_scope_instance(
            "scope.region.marches",
            "region",
            Some("scope.region.theland"),
            "The Marches",
        )
        .expect("scope instance");
}

/// Seed one event (pressure fixture; events gate to live rows by PK).
fn seed_event(store: &Store, raw: &str, day_number: i64) {
    create_event(
        store,
        &EventRecord {
            event_id: id(raw),
            scope_anchor: id("scope.region.theland"),
            scheduled_date: Date::try_from_day_number(day_number).expect("valid day"),
            window_start: None,
            window_end: None,
            player_agreed: false,
            undecided: false,
            world_event: false,
            visibility: Visibility::Player,
            prereqs: vec![],
            resource_reqs: vec![],
        },
    )
    .expect("seed event");
}

/// Seed one live catalog entry (task 0007-T5 seam flip: cohesion stock
/// refs gate to LIVE `item_catalog` rows at write).
fn seed_catalog_item(store: &Store, raw: &str) {
    serious_tavern::items::create_catalog_item(
        store,
        &id(raw),
        serious_tavern::items::Provenance::Campaign,
        "Iron ingot",
        "Standard worked iron.",
        "materials",
        None,
        &json!({}),
    )
    .expect("seed catalog item");
}

/// Seed an edge through the gated surface (fixture for cohesion
/// conflict refs / org endpoint cases).
fn seed_edge(store: &Store, edge: &str, from: &EntityId, to: &EntityId, kind: &str) {
    create_edge(
        store,
        &id(edge),
        &format!("label-{edge}"),
        from,
        to,
        false,
        kind,
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("seed edge");
}

/// Seed an edge row directly (bypassing the create gates — characters
/// `seed_dangling_row` precedent) so its refs dangle; `witness` adds
/// one `believed_by` entry.
fn seed_raw_edge(store: &Store, edge: &str, from: &str, to: &str, witness: Option<&str>) {
    let witnesses = match witness {
        Some(w) => json!([w]),
        None => json!([]),
    };
    store
        .query(
            "INSERT INTO edges \
             (id, label, from_id, to_id, directed, kind, strength, visibility, \
              scope_ref, belief_ref, believed_by) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(id(edge).as_str().to_string()),
                Value::Text("raw".to_string()),
                Value::Text(from.to_string()),
                Value::Text(to.to_string()),
                Value::Integer(0),
                Value::Text("family".to_string()),
                Value::Null,
                Value::Text("player".to_string()),
                Value::Null,
                Value::Null,
                Value::Text(witnesses.to_string()),
            ],
        )
        .expect("seed raw edge");
}

/// Seed an org row directly (bypassing the create gates — characters
/// `seed_dangling_row` precedent) so its refs dangle. Only the columns
/// the dangling report reads need meaningful values; the rest are a
/// minimal VALID row (every stored column must parse on read).
#[allow(clippy::too_many_arguments)]
fn seed_raw_org(
    store: &Store,
    org: &str,
    scope_ref: Option<&str>,
    membership: &str,
    structure: &str,
    cohesion_inputs: &str,
) {
    store
        .query(
            "INSERT INTO orgs (org_id, kind, label, purpose, provenance, \
             archetype_ref, scope_ref, visibility, structure, membership, \
             cohesion_inputs, cohesion_level) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(id(org).as_str().to_string()),
                Value::Text("faction".to_string()),
                Value::Text("raw".to_string()),
                Value::Text(String::new()),
                Value::Text("campaign".to_string()),
                Value::Null,
                scope_ref
                    .map(|s| Value::Text(s.to_string()))
                    .unwrap_or(Value::Null),
                Value::Text("player".to_string()),
                Value::Text(structure.to_string()),
                Value::Text(membership.to_string()),
                Value::Text(cohesion_inputs.to_string()),
                Value::Text("cohesive".to_string()),
            ],
        )
        .expect("seed raw org");
}

/// Canonical org create-args builder: a campaign faction org with
/// fixture defaults; tests override only what they exercise
/// (struct-update style, the `ev()` events.rs precedent).
struct OrgArgs {
    id: EntityId,
    kind: String,
    provenance: Provenance,
    archetype_ref: Option<EntityId>,
    label: String,
    purpose: String,
    visibility: String,
    scope_ref: Option<EntityId>,
    membership: Vec<EntityId>,
    structure: OrgStructure,
    cohesion_inputs: CohesionInputs,
    cohesion_level: String,
}

impl OrgArgs {
    fn new(raw: &str) -> Self {
        OrgArgs {
            id: id(raw),
            kind: "faction".to_string(),
            provenance: Provenance::Campaign,
            archetype_ref: None,
            label: format!("label-{raw}"),
            purpose: "purpose".to_string(),
            visibility: "player".to_string(),
            scope_ref: None,
            membership: Vec::new(),
            structure: OrgStructure::default(),
            cohesion_inputs: CohesionInputs::default(),
            cohesion_level: "cohesive".to_string(),
        }
    }

    fn create(&self, store: &Store) -> Result<(), OrgError> {
        create_org(
            store,
            &self.id,
            &self.kind,
            self.provenance,
            self.archetype_ref.as_ref(),
            &self.label,
            &self.purpose,
            self.scope_ref.as_ref(),
            &self.visibility,
            &self.structure,
            &self.membership,
            &self.cohesion_inputs,
            &self.cohesion_level,
        )
    }
}

// --- area 1: CRUD round-trip (D5.1) ---------------------------------------------

#[test]
fn crud_roundtrip_fields_exact() {
    let tmp = TempStore::new("roundtrip");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    let carol = seed_char(&store, "char.npc.carol", "Carol");
    scope_fixture(&store);
    seed_event(&store, "event.main.harvest", 10);
    seed_edge(&store, "rel.edge.alice-bob", &alice, &bob, "ally");
    // T5 seam flip: stock refs gate to LIVE catalog rows — seed the ref.
    seed_catalog_item(&store, "item.catalog.iron");

    let mut structure = OrgStructure {
        leadership: vec![alice.clone()],
        ..Default::default()
    };
    structure.offices.insert("regent".to_string(), bob.clone());
    let inputs = CohesionInputs {
        stock: vec![StockItem {
            item_ref: id("item.catalog.iron"),
            qty: 3,
        }],
        conflicts: vec![id("rel.edge.alice-bob")],
        pressure: CohesionPressure {
            events: vec![id("event.main.harvest")],
            scopes: vec![id("scope.region.theland")],
        },
        rep: vec![id("rep.fame.honor")],
    };

    // T4 flip: rep refs are LIVENESS-GATED at write — seed a live rep
    // for the ref above (holder char + faction org must be live rows).
    OrgArgs::new("org.faction.seed")
        .create(&store)
        .expect("seed faction org");
    create_rep(
        &store,
        &id("rep.fame.honor"),
        &alice,
        &id("org.faction.seed"),
        Visibility::Player,
    )
    .expect("seed live rep");

    let mut a = OrgArgs::new("org.faction.crown");
    a.label = "The Crown".to_string();
    a.purpose = "Rule the realm".to_string();
    a.visibility = "gm".to_string();
    a.scope_ref = Some(id("scope.region.theland"));
    a.structure = structure;
    a.membership = vec![alice.clone(), bob.clone(), carol.clone()];
    a.cohesion_inputs = inputs;
    a.cohesion_level = "strained".to_string();
    a.create(&store).expect("create org");

    // Every stored field survives the read path (exact round-trip).
    let got = get_org(&store, &id("org.faction.crown"), None)
        .expect("get")
        .expect("present");
    assert_eq!(got.id, id("org.faction.crown"));
    assert_eq!(got.kind, "faction");
    assert_eq!(got.label, "The Crown");
    assert_eq!(got.purpose, "Rule the realm");
    assert_eq!(got.provenance, Provenance::Campaign);
    assert_eq!(got.archetype_ref, None);
    assert_eq!(got.scope_ref, Some(id("scope.region.theland")));
    assert_eq!(got.visibility, Visibility::Gm);
    assert_eq!(got.structure, a.structure);
    assert_eq!(got.membership, vec![alice, bob, carol]);
    assert_eq!(got.cohesion_inputs, a.cohesion_inputs);
    assert_eq!(got.cohesion_level, "strained");

    // Unknown id → Ok(None), not an error (absent ≠ corrupt).
    assert!(
        get_org(&store, &id("org.faction.nope"), None)
            .expect("get")
            .is_none()
    );

    // ensure_tables is idempotent (DDL is CREATE TABLE IF NOT EXISTS;
    // the ensure step runs on every Store::create/open AND here twice).
    ensure_tables(&store).expect("ensure 1");
    ensure_tables(&store).expect("ensure 2");
}

#[test]
fn list_order_and_visibility_filtering() {
    let tmp = TempStore::new("list");
    let store = tmp.create();
    // Created out of order: list must ORDER BY id (deterministic).
    OrgArgs::new("org.faction.zeta")
        .create(&store)
        .expect("seed zeta");
    let mut beta = OrgArgs::new("org.guild.beta");
    beta.kind = "guild".to_string(); // kind IS the id's kind segment
    beta.create(&store).expect("seed beta");
    let mut gm = OrgArgs::new("org.faction.alpha");
    gm.visibility = "gm".to_string();
    gm.create(&store).expect("seed alpha");

    let all = list_orgs(&store, None).expect("list gm");
    let ids: Vec<String> = all.iter().map(|o| o.id.as_str().to_string()).collect();
    assert_eq!(
        ids,
        vec!["org.faction.alpha", "org.faction.zeta", "org.guild.beta"]
    );

    // Player audience hides the gm-tagged row (§1.6: the layer FILTERS,
    // never deletes).
    let players = list_orgs(&store, Some(Visibility::Player)).expect("list player");
    let player_ids: Vec<String> = players.iter().map(|o| o.id.as_str().to_string()).collect();
    assert_eq!(player_ids, vec!["org.faction.zeta", "org.guild.beta"]);

    // get_org applies the same audience filter.
    assert!(
        get_org(&store, &id("org.faction.alpha"), Some(Visibility::Player))
            .expect("get")
            .is_none()
    );
    assert!(
        get_org(&store, &id("org.faction.alpha"), None)
            .expect("get")
            .is_some()
    );
    assert!(
        get_org(&store, &id("org.faction.zeta"), Some(Visibility::Player))
            .expect("get")
            .is_some()
    );
}

// --- area 2: membership ordering (D5.2) ------------------------------------------

#[test]
fn membership_order_preserved_replaced_duplicates() {
    let tmp = TempStore::new("membership");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    let carol = seed_char(&store, "char.npc.carol", "Carol");
    let org = id("org.faction.council");

    let mut a = OrgArgs::new("org.faction.council");
    a.membership = vec![bob.clone(), alice.clone(), carol.clone()];
    a.create(&store).expect("create");

    // Exact order preserved on read (array order IS membership order —
    // §4.3 "explicit ORDERED reference list, never positional").
    let got = get_org(&store, &org, None).expect("get").expect("present");
    assert_eq!(
        got.membership,
        vec![bob.clone(), alice.clone(), carol.clone()]
    );

    // Update REPLACES the order wholesale (Some = replace as a unit).
    update_org(
        &store,
        &org,
        None,
        None,
        None,
        None,
        Some(&[carol.clone(), alice.clone(), bob.clone()]),
        None,
        None,
    )
    .expect("reorder");
    let got = get_org(&store, &org, None).expect("get").expect("present");
    assert_eq!(got.membership, vec![carol, alice.clone(), bob.clone()]);

    // Duplicates are allowed (membership is a list, not a set — D2
    // record; identity by ID, order is data).
    update_org(
        &store,
        &org,
        None,
        None,
        None,
        None,
        Some(&[alice.clone(), alice.clone()]),
        None,
        None,
    )
    .expect("dup ok");
    let got = get_org(&store, &org, None).expect("get").expect("present");
    assert_eq!(got.membership, vec![alice.clone(), alice]);

    // Empty membership is fine (DDL default `[]`).
    update_org(&store, &org, None, None, None, None, Some(&[]), None, None).expect("empty ok");
    let got = get_org(&store, &org, None).expect("get").expect("present");
    assert!(got.membership.is_empty());
}

// --- area 3: cohesion level round-trip + update guards (D5.3) -------------------

#[test]
fn cohesion_level_roundtrip_and_update_guards() {
    let tmp = TempStore::new("cohesion");
    let store = tmp.create();
    let org = id("org.faction.crown");
    OrgArgs::new("org.faction.crown")
        .create(&store)
        .expect("seed");
    // (level override via args builder default would be "cohesive";
    // exercise the free-text value explicitly.)
    update_org(
        &store,
        &org,
        None,
        None,
        None,
        None,
        None,
        None,
        Some("strained"),
    )
    .expect("set level");

    // Set/read exact (free data value — NOT a hard-coded enum; §4.3).
    let got = get_org(&store, &org, None).expect("get").expect("present");
    assert_eq!(got.cohesion_level, "strained");

    // Mutable via update_org.
    update_org(
        &store,
        &org,
        None,
        None,
        None,
        None,
        None,
        None,
        Some("fractured"),
    )
    .expect("update level");
    let got = get_org(&store, &org, None).expect("get").expect("present");
    assert_eq!(got.cohesion_level, "fractured");

    // All-None update → named NoChange (not a silent no-op).
    let err = update_org(&store, &org, None, None, None, None, None, None, None)
        .expect_err("no-op refused");
    match err {
        OrgError::NoChange { id } => assert_eq!(id, org.as_str()),
        other => panic!("wrong error: {other:?}"),
    }

    // Unknown id → UnknownOrg.
    let err = update_org(
        &store,
        &id("org.faction.nope"),
        Some("edited"),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .expect_err("unknown");
    assert!(matches!(err, OrgError::UnknownOrg { .. }));

    // Baseline rows are immutable content (D4 fetch_mutable guard).
    let base = id("org.faction.archetype");
    let mut a = OrgArgs::new("org.faction.archetype");
    a.provenance = Provenance::Baseline;
    a.create(&store).expect("seed baseline");
    let err = update_org(
        &store,
        &base,
        Some("edited"),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .expect_err("immutable");
    assert!(matches!(err, OrgError::ImmutableBaseline { .. }));

    // Baseline orgs ARE retirable (T2 D4 precedent).
    retire_org(&store, &base, "archived").expect("retire baseline");
    assert!(get_org(&store, &base, None).expect("get").is_none());
}

// --- area 4: orgs as edge endpoints (D5.4, acceptance item) ---------------------

#[test]
fn orgs_as_edge_endpoints() {
    let tmp = TempStore::new("endpoints");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    OrgArgs::new("org.faction.crown")
        .create(&store)
        .expect("seed crown");
    let mut thieves = OrgArgs::new("org.guild.thieves");
    thieves.kind = "guild".to_string(); // kind IS the id's kind segment
    thieves.create(&store).expect("seed thieves");

    // Live org endpoints succeed + round-trip (both positions).
    create_edge(
        &store,
        &id("rel.edge.crown-alice"),
        "label",
        &id("org.faction.crown"),
        &alice,
        true,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("org endpoint edge");
    create_edge(
        &store,
        &id("rel.edge.thieves-alice"),
        "label",
        &id("org.guild.thieves"),
        &alice,
        false,
        "trade",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("org endpoint edge");
    let got = get_edge(&store, &id("rel.edge.crown-alice"), None)
        .expect("get")
        .expect("present");
    assert_eq!(got.from_id, id("org.faction.crown"));
    assert_eq!(got.to_id, alice);

    // Unknown org endpoint → the single named UnknownEndpoint refusal.
    let err = create_edge(
        &store,
        &id("rel.edge.ghost"),
        "label",
        &id("org.faction.ghost"),
        &alice,
        false,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect_err("refused");
    match err {
        EdgeError::UnknownEndpoint { endpoint, .. } => {
            assert_eq!(endpoint, "org.faction.ghost");
        }
        other => panic!("wrong error: {other:?}"),
    }

    // Retired org endpoint refused (retire = hard DELETE + tombstone).
    OrgArgs::new("org.faction.temp")
        .create(&store)
        .expect("seed temp");
    retire_org(&store, &id("org.faction.temp"), "gone").expect("retire");
    let err = create_edge(
        &store,
        &id("rel.edge.temp-alice"),
        "label",
        &id("org.faction.temp"),
        &alice,
        false,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect_err("refused");
    assert!(matches!(err, EdgeError::UnknownEndpoint { .. }));
}

#[test]
fn edges_report_classifies_org_refs() {
    let tmp = TempStore::new("edges-report");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    // Live org + gated edge through it; retired afterwards → the report
    // must classify it Retired (retired ≠ missing, tombstone wins).
    OrgArgs::new("org.faction.crown")
        .create(&store)
        .expect("seed crown");
    seed_edge(
        &store,
        "rel.edge.crown-alice",
        &id("org.faction.crown"),
        &alice,
        "ally",
    );
    // Belief seam ref: existence-gated at create (0008-T3 D4) — seed a
    // LIVE belief for the edge to refer; a live ref never appears in
    // the report either way.
    create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("seed belief");
    create_edge(
        &store,
        &id("rel.edge.alice-bob-belief"),
        "label",
        &alice,
        &bob,
        false,
        "ally",
        None,
        "player",
        None,
        Some(&id("belief.conviction.trust")),
        &[],
    )
    .expect("belief edge");
    retire_org(&store, &id("org.faction.crown"), "dissolved").expect("retire");

    // Raw-seeded ghost org endpoint → Missing.
    seed_raw_edge(
        &store,
        "rel.edge.ghost",
        "org.faction.ghost",
        "char.npc.alice",
        None,
    );
    // Raw-seeded ghost org WITNESS: dangling-only class — never
    // write-gated (T3 ruling), but REPORTED (same classification class
    // as char witnesses; §1.2 "never fatal, never silent").
    seed_raw_edge(
        &store,
        "rel.edge.witnessed",
        "char.npc.alice",
        "char.npc.bob",
        Some("org.faction.ghost-witness"),
    );

    let report = edge_dangling_report(&store).expect("report");
    let status = |raw: &str| {
        report
            .entries
            .iter()
            .find(|e| e.id.as_str() == raw)
            .map(|e| e.status)
    };
    assert_eq!(status("org.faction.crown"), Some(RefStatus::Retired));
    assert_eq!(status("org.faction.ghost"), Some(RefStatus::Missing));
    assert_eq!(
        status("org.faction.ghost-witness"),
        Some(RefStatus::Missing)
    );
    // Live refs never reported — including the live belief seam.
    assert_eq!(status("char.npc.alice"), None);
    assert_eq!(status("char.npc.bob"), None);
    assert_eq!(status("belief.conviction.trust"), None);
}

// --- area 5: named rejections (D5.5) ---------------------------------------------

#[test]
fn create_rejections_identity() {
    let tmp = TempStore::new("rejections-identity");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");

    // EmptyLabel FIRST (T2 NIT-1 ordering lesson — checked before id).
    let mut a = OrgArgs::new("org.faction.empty");
    a.label = String::new();
    let err = a.create(&store).expect_err("refused");
    assert!(matches!(err, OrgError::EmptyLabel { .. }));

    // Bad domain: char.* id on create_org.
    let mut a = OrgArgs::new("org.faction.dom");
    a.id = alice.clone();
    let err = a.create(&store).expect_err("refused");
    match err {
        OrgError::BadDomain { raw } => assert_eq!(raw, "char.npc.alice"),
        other => panic!("wrong error: {other:?}"),
    }

    // id-kind mismatch + non-word-segment kind → BadKind.
    let mut a = OrgArgs::new("org.faction.guild");
    a.kind = "clan".to_string();
    assert!(matches!(a.create(&store), Err(OrgError::BadKind { .. })));
    let mut a = OrgArgs::new("org.faction.guild");
    a.kind = "two words".to_string();
    assert!(matches!(a.create(&store), Err(OrgError::BadKind { .. })));

    // DuplicateOrg.
    OrgArgs::new("org.faction.guild")
        .create(&store)
        .expect("seed guild");
    let err = OrgArgs::new("org.faction.guild")
        .create(&store)
        .expect_err("dup");
    match err {
        OrgError::DuplicateOrg { id } => assert_eq!(id, "org.faction.guild"),
        other => panic!("wrong error: {other:?}"),
    }

    // Archetype gate: unknown ref AND non-baseline row are ONE named
    // error (D1 — single UnknownArchetype variant).
    let mut a = OrgArgs::new("org.faction.child1");
    a.archetype_ref = Some(id("org.faction.nope"));
    let err = a.create(&store).expect_err("refused");
    match err {
        OrgError::UnknownArchetype { archetype_ref, .. } => {
            assert_eq!(archetype_ref, "org.faction.nope");
        }
        other => panic!("wrong error: {other:?}"),
    }
    let mut a = OrgArgs::new("org.faction.child2");
    a.archetype_ref = Some(id("org.faction.guild")); // campaign row
    assert!(matches!(
        a.create(&store),
        Err(OrgError::UnknownArchetype { .. })
    ));

    // Baseline archetype is the ONLY accepted form (positive control).
    let mut base = OrgArgs::new("org.faction.arch");
    base.provenance = Provenance::Baseline;
    base.create(&store).expect("seed baseline arch");
    let mut child = OrgArgs::new("org.faction.child3");
    child.archetype_ref = Some(id("org.faction.arch"));
    child.create(&store).expect("baseline archetype accepted");

    // BadVisibility.
    let mut a = OrgArgs::new("org.faction.secret");
    a.visibility = "secret".to_string();
    let err = a.create(&store).expect_err("refused");
    match err {
        OrgError::BadVisibility { raw } => assert_eq!(raw, "secret"),
        other => panic!("wrong error: {other:?}"),
    }

    // EmptyCohesionLevel (required non-empty data).
    let mut a = OrgArgs::new("org.faction.nolevel");
    a.cohesion_level = String::new();
    assert!(matches!(
        a.create(&store),
        Err(OrgError::EmptyCohesionLevel { .. })
    ));
}

#[test]
fn create_rejections_refs() {
    let tmp = TempStore::new("rejections-refs");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    scope_fixture(&store);
    seed_event(&store, "event.main.harvest", 10);
    seed_edge(&store, "rel.edge.alice-bob", &alice, &bob, "ally");
    // T5 seam flip: stock refs gate to LIVE catalog rows — seed the ref.
    seed_catalog_item(&store, "item.catalog.iron");

    // Ghost char in membership / leadership / offices → ONE named error.
    let mut a = OrgArgs::new("org.faction.ghost-mem");
    a.membership = vec![id("char.npc.ghost")];
    let err = a.create(&store).expect_err("refused");
    match err {
        OrgError::UnknownCharMember { member, .. } => {
            assert_eq!(member, "char.npc.ghost");
        }
        other => panic!("wrong error: {other:?}"),
    }
    let mut a = OrgArgs::new("org.faction.ghost-lead");
    a.structure.leadership = vec![id("char.npc.ghost")];
    assert!(matches!(
        a.create(&store),
        Err(OrgError::UnknownCharMember { .. })
    ));
    let mut a = OrgArgs::new("org.faction.ghost-office");
    a.structure
        .offices
        .insert("steward".to_string(), id("char.npc.ghost"));
    assert!(matches!(
        a.create(&store),
        Err(OrgError::UnknownCharMember { .. })
    ));

    // Stock: grammar-only ref (non item.catalog.*) + negative qty.
    let mut a = OrgArgs::new("org.faction.bad-stock-ref");
    a.cohesion_inputs.stock = vec![StockItem {
        item_ref: alice.clone(),
        qty: 1,
    }];
    assert!(matches!(
        a.create(&store),
        Err(OrgError::BadStockRef { .. })
    ));
    let mut a = OrgArgs::new("org.faction.neg-qty");
    a.cohesion_inputs.stock = vec![StockItem {
        item_ref: id("item.catalog.iron"),
        qty: -1,
    }];
    let err = a.create(&store).expect_err("refused");
    match err {
        OrgError::BadStockQty { raw } => assert_eq!(raw, "-1"),
        other => panic!("wrong error: {other:?}"),
    }

    // Conflicts: existence-gated vs the edges table.
    let mut a = OrgArgs::new("org.faction.bad-conflict");
    a.cohesion_inputs.conflicts = vec![id("rel.edge.ghost")];
    let err = a.create(&store).expect_err("refused");
    match err {
        OrgError::UnknownConflictEdge { conflict, .. } => {
            assert_eq!(conflict, "rel.edge.ghost");
        }
        other => panic!("wrong error: {other:?}"),
    }

    // Pressure: events existence-gated; scopes live-instance gate.
    let mut a = OrgArgs::new("org.faction.bad-event");
    a.cohesion_inputs.pressure.events = vec![id("event.main.ghost")];
    assert!(matches!(
        a.create(&store),
        Err(OrgError::UnknownPressureEvent { .. })
    ));
    let mut a = OrgArgs::new("org.faction.bad-scope");
    a.cohesion_inputs.pressure.scopes = vec![id("scope.region.nowhere")];
    assert!(matches!(
        a.create(&store),
        Err(OrgError::UnknownPressureScope { .. })
    ));

    // rep seam: grammar fires FIRST (a non-rep ref refuses BadRepRef
    // before any liveness gate — the T4 flip keeps grammar-first order).
    let mut a = OrgArgs::new("org.faction.bad-rep");
    a.cohesion_inputs.rep = vec![alice.clone()];
    assert!(matches!(a.create(&store), Err(OrgError::BadRepRef { .. })));

    // Org scope_ref: grammar + live-instance gate.
    let mut a = OrgArgs::new("org.faction.bad-scoperef");
    a.scope_ref = Some(alice.clone());
    assert!(matches!(
        a.create(&store),
        Err(OrgError::BadScopeRef { .. })
    ));
    let mut a = OrgArgs::new("org.faction.unknown-scoperef");
    a.scope_ref = Some(id("scope.region.nowhere"));
    assert!(matches!(
        a.create(&store),
        Err(OrgError::UnknownScopeRef { .. })
    ));

    // T4 flip: rep refs are LIVENESS-GATED — seed a live rep so the
    // positive control's rep reference resolves (holder + faction must
    // be live rows).
    OrgArgs::new("org.faction.seed")
        .create(&store)
        .expect("seed faction org");
    create_rep(
        &store,
        &id("rep.fame.honor"),
        &alice,
        &id("org.faction.seed"),
        Visibility::Player,
    )
    .expect("seed live rep");

    // Positive control: every live ref class passes (rep included —
    // liveness-gated since the T4 flip).
    let mut a = OrgArgs::new("org.faction.live-refs");
    a.scope_ref = Some(id("scope.region.theland"));
    a.membership = vec![alice.clone()];
    a.structure.leadership = vec![bob.clone()];
    a.cohesion_inputs.stock = vec![StockItem {
        item_ref: id("item.catalog.iron"),
        qty: 0, // qty 0 is legal (T5: existence gate is live, qty unchanged)
    }];
    a.cohesion_inputs.conflicts = vec![id("rel.edge.alice-bob")];
    a.cohesion_inputs.pressure.events = vec![id("event.main.harvest")];
    a.cohesion_inputs.pressure.scopes = vec![id("scope.region.marches")];
    a.cohesion_inputs.rep = vec![id("rep.fame.honor")];
    a.create(&store).expect("live refs accepted");
}

// --- area 6: org dangling report (D5.6) ------------------------------------------

#[test]
fn org_report_retired_vs_missing_deterministic() {
    let tmp = TempStore::new("org-report");
    let store = tmp.create();
    let old = seed_char(&store, "char.npc.old", "Old");
    let live = seed_char(&store, "char.npc.live", "Live");
    scope_fixture(&store);
    retire_character(&store, &old, "passed on").expect("retire char");

    // Raw-seed an org whose refs dangle in every reported class.
    let membership = json!(["char.npc.old", "char.npc.ghost-member"]).to_string();
    let structure = json!({
        "leadership": ["char.npc.ghost-lead"],
        "offices": { "steward": "char.npc.ghost-steward" },
    })
    .to_string();
    let inputs = json!({
        "stock": [],
        "conflicts": ["rel.edge.ghost-edge"],
        "pressure": {
            "events": ["event.main.ghost-event"],
            "scopes": ["scope.region.ghost-scope"],
        },
        "rep": ["rep.fame.ghost"],
    })
    .to_string();
    seed_raw_org(
        &store,
        "org.faction.raw",
        Some("scope.region.ghost-anchor"),
        &membership,
        &structure,
        &inputs,
    );

    // A live-ref org in the SAME store stays silent (live refs absent).
    let mut a = OrgArgs::new("org.faction.clean");
    a.scope_ref = Some(id("scope.region.theland"));
    a.membership = vec![live.clone()];
    a.create(&store).expect("clean org");

    let report = dangling_report(&store).expect("report");
    let status = |raw: &str| {
        report
            .entries
            .iter()
            .find(|e| e.id.as_str() == raw)
            .map(|e| e.status)
    };
    // retired ≠ missing (tombstone wins over absent, §1.8).
    assert_eq!(status("char.npc.old"), Some(RefStatus::Retired));
    assert_eq!(status("char.npc.ghost-member"), Some(RefStatus::Missing));
    assert_eq!(status("char.npc.ghost-lead"), Some(RefStatus::Missing));
    assert_eq!(status("char.npc.ghost-steward"), Some(RefStatus::Missing));
    assert_eq!(status("rel.edge.ghost-edge"), Some(RefStatus::Missing));
    assert_eq!(status("event.main.ghost-event"), Some(RefStatus::Missing));
    assert_eq!(status("scope.region.ghost-scope"), Some(RefStatus::Missing));
    // T4 flip: rep refs JOIN the report — a dangling rep ref is Missing.
    assert_eq!(status("rep.fame.ghost"), Some(RefStatus::Missing));
    assert_eq!(
        status("scope.region.ghost-anchor"),
        Some(RefStatus::Missing)
    );
    // Live refs are never reported.
    assert_eq!(status("char.npc.live"), None);
    assert_eq!(status("scope.region.theland"), None);

    // Byte-determinism: repeated runs are byte-equal (sorted render).
    let again = dangling_report(&store).expect("report again");
    assert_eq!(report, again);
    assert_eq!(report.render(), again.render());
}

#[test]
fn org_report_resolves_stock_and_rep_refs() {
    let tmp = TempStore::new("seams");
    let store = tmp.create();
    // T5 seam flip: item.catalog.* stock refs RESOLVE in the org
    // dangling report (live catalog row → silent; retired row →
    // Retired). T4 flip (tension T3-a): rep.* JOINS the report —
    // liveness-gated at write, resolved here against the rep table +
    // tombstones (live → silent; retired → Retired). The T3 "rep stays
    // excluded" coverage inverts below — it is not deleted.
    seed_catalog_item(&store, "item.catalog.iron");
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    OrgArgs::new("org.faction.seed")
        .create(&store)
        .expect("seed faction org");
    create_rep(
        &store,
        &id("rep.fame.honor"),
        &alice,
        &id("org.faction.seed"),
        Visibility::Player,
    )
    .expect("seed live rep");
    let mut a = OrgArgs::new("org.faction.seams");
    a.cohesion_inputs.stock = vec![StockItem {
        item_ref: id("item.catalog.iron"),
        qty: 5,
    }];
    a.cohesion_inputs.rep = vec![id("rep.fame.honor")];
    a.create(&store).expect("org with seam refs");
    let report = dangling_report(&store).expect("report");
    assert!(
        report.is_empty(),
        "live stock + live rep refs leaked: {}",
        report.render()
    );

    // A retired catalog entry shows up as Retired (tombstone beats
    // absence, §1.8) — never Missing.
    serious_tavern::items::retire_catalog_item(&store, &id("item.catalog.iron"), "melted down")
        .expect("retire catalog item");
    let report = dangling_report(&store).expect("report");
    let status = report
        .entries
        .iter()
        .find(|e| e.id.as_str() == "item.catalog.iron")
        .map(|e| e.status);
    assert_eq!(
        status,
        Some(RefStatus::Retired),
        "retired stock ref misclassified: {:?}",
        report.render()
    );
    // The LIVE rep ref stays silent — liveness, not exclusion.
    assert!(
        !report
            .entries
            .iter()
            .any(|e| e.id.as_str().starts_with("rep.")),
        "live rep ref leaked: {}",
        report.render()
    );

    // T4 flip: retiring the rep makes it RESOLVE as Retired in the
    // report — the T3 "rep stays excluded" seam is inverted (rep refs
    // are liveness-resolved like stock, named distinctly per §1.2).
    retire_rep(&store, &id("rep.fame.honor")).expect("retire rep");
    let report = dangling_report(&store).expect("report");
    let rep_status = report
        .entries
        .iter()
        .find(|e| e.id.as_str() == "rep.fame.honor")
        .map(|e| e.status);
    assert_eq!(
        rep_status,
        Some(RefStatus::Retired),
        "retired rep ref misclassified: {:?}",
        report.render()
    );
    // Determinism: repeated runs are byte-equal.
    assert_eq!(
        report.render(),
        dangling_report(&store).expect("report again").render()
    );
}

// --- update/retire guards (D4: changed-field gates re-run BEFORE the
// UPDATE; retire refuses unknown ids WITHOUT minting a tombstone — the
// T3 `update_edge` bad-kind + `retire_edge` ghost precedents) -----------------

#[test]
fn update_regates_changed_fields() {
    let tmp = TempStore::new("update-regates");
    let store = tmp.create();
    let org = id("org.faction.crown");
    OrgArgs::new("org.faction.crown")
        .create(&store)
        .expect("seed");

    // A VALID companion field + an INVALID membership: the gate refuses
    // AND the write is atomic — the valid field is unchanged (changed-
    // field gates re-run BEFORE the UPDATE, T2/D4 ordering).
    let err = update_org(
        &store,
        &org,
        Some("edited"),
        None,
        None,
        None,
        Some(&[id("char.npc.ghost")]),
        None,
        None,
    )
    .expect_err("ghost member refused");
    match err {
        OrgError::UnknownCharMember { member, .. } => {
            assert_eq!(member, "char.npc.ghost");
        }
        other => panic!("wrong error: {other:?}"),
    }
    let got = get_org(&store, &org, None).expect("get").expect("present");
    assert_eq!(got.purpose, "purpose"); // unchanged — gate ran before write

    // Bad visibility string on update → named BadVisibility.
    let err = update_org(
        &store,
        &org,
        None,
        None,
        Some("secret"),
        None,
        None,
        None,
        None,
    )
    .expect_err("bad visibility");
    match err {
        OrgError::BadVisibility { raw } => assert_eq!(raw, "secret"),
        other => panic!("wrong error: {other:?}"),
    }

    // Empty cohesion level on update → named EmptyCohesionLevel.
    let err = update_org(&store, &org, None, None, None, None, None, None, Some(""))
        .expect_err("empty level");
    assert!(matches!(err, OrgError::EmptyCohesionLevel { .. }));
}

#[test]
fn retire_unknown_org_mints_no_tombstone() {
    let tmp = TempStore::new("retire-unknown");
    let store = tmp.create();
    // Unknown id refuses with the named UnknownOrg AND mints NO
    // tombstone — a ref to a never-existent id must classify Missing,
    // never Retired (T3 retire_edge precedent, §1.2).
    let ghost = id("org.faction.ghost");
    let err = retire_org(&store, &ghost, "never existed").expect_err("refused");
    match err {
        OrgError::UnknownOrg { id } => assert_eq!(id, "org.faction.ghost"),
        other => panic!("wrong error: {other:?}"),
    }
    assert!(
        tombstone::get(&store, &ghost)
            .expect("tombstone ghost")
            .is_none()
    );
}
