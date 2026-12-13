//! T4 integration suite (§3.1 two-tier lore): two-tier CRUD round-trips,
//! the static-immutability guard, scope-anchor queries, visibility
//! round-trips + GM-tag filtering, and the named-error rejections with
//! verbatim Display strings.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use serious_tavern::store::{LoreTier, Store, StoreError, Visibility};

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
            "st-lore-{}-{}-{}.doltlite",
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

/// Build the canonical T4 fixture: one scope instance (`scope.settlement.tharren`)
/// and two declared lore kinds (`entry`, `item`).
fn fixture() -> (TempStore, Store) {
    let tmp = TempStore::new("fixture");
    let store = tmp.create();
    store
        .declare_scope_kind("settlement", None, "Settlements")
        .expect("declare scope kind");
    store
        .declare_scope_instance("scope.settlement.tharren", "settlement", None, "Tharren")
        .expect("declare scope instance");
    for (kind, label) in [("entry", "Entries"), ("item", "Items")] {
        store
            .declare_lore_kind(kind, label)
            .expect("declare lore kind");
    }
    (tmp, store)
}

/// Create a lore record with the fixture's defaults (kind `entry`,
/// evolving tier, Tharren anchor); returns the record id for assertions.
fn add_entry(store: &Store, lore_id: &str, tier: &str, visibility: Visibility) {
    store
        .create_lore_record(
            lore_id,
            "entry",
            tier,
            "scope.settlement.tharren",
            visibility,
            &json!({"text": "the silver key opens the old gate"}),
            "Silver Key",
        )
        .unwrap_or_else(|e| panic!("create lore `{lore_id}`: {e}"));
}

/// Assert the store-level error is a lore error carrying `inner`, with the
/// expected verbatim Display (prefix + named reason).
fn assert_lore_error(err: StoreError, expected: &str) {
    match &err {
        StoreError::Lore(_) => {}
        other => panic!("expected StoreError::Lore, got {other:?}"),
    }
    assert_eq!(err.to_string(), format!("lore error: {expected}"));
}

#[test]
fn two_tier_crud_round_trip() {
    let (_tmp, store) = fixture();
    add_entry(
        &store,
        "lore.entry.silver-key",
        "evolving",
        Visibility::Player,
    );
    store
        .create_lore_record(
            "lore.item.fixed-point",
            "item",
            "static",
            "scope.settlement.tharren",
            Visibility::Gm,
            &json!({"secret": true}),
            "Fixed point",
        )
        .unwrap();

    // Every field of the evolving record round-trips exactly.
    let rec = store
        .get_lore_record("lore.entry.silver-key")
        .unwrap()
        .expect("evolving record present");
    assert_eq!(rec.id.as_str(), "lore.entry.silver-key");
    assert_eq!(rec.kind, "entry");
    assert_eq!(rec.tier, LoreTier::Evolving);
    assert_eq!(rec.scope_anchor.as_str(), "scope.settlement.tharren");
    assert_eq!(rec.visibility, Visibility::Player);
    assert_eq!(
        rec.body,
        json!({"text": "the silver key opens the old gate"})
    );
    assert_eq!(rec.label, "Silver Key");

    // The static record round-trips too (creating static rows is allowed).
    let fixed = store
        .get_lore_record("lore.item.fixed-point")
        .unwrap()
        .expect("static record present");
    assert_eq!(fixed.tier, LoreTier::Static);
    assert_eq!(fixed.kind, "item");
    assert_eq!(fixed.visibility, Visibility::Gm);
    assert_eq!(fixed.body, json!({"secret": true}));
    assert_eq!(fixed.label, "Fixed point");

    // Tier filter (indexed), deterministic order.
    let statics = store.list_lore_by_tier(LoreTier::Static).unwrap();
    assert_eq!(
        statics.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["lore.item.fixed-point"]
    );
    let evolving = store.list_lore_by_tier(LoreTier::Evolving).unwrap();
    assert_eq!(
        evolving.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["lore.entry.silver-key"]
    );

    // Update the evolving record — every mutable field changes exactly.
    store
        .update_lore_record(
            "lore.entry.silver-key",
            "item",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Gm,
            &json!({"text": "updated"}),
            "Updated",
        )
        .unwrap();
    let updated = store
        .get_lore_record("lore.entry.silver-key")
        .unwrap()
        .expect("record still present");
    assert_eq!(updated.id.as_str(), "lore.entry.silver-key");
    assert_eq!(updated.kind, "item");
    assert_eq!(updated.tier, LoreTier::Evolving);
    assert_eq!(updated.scope_anchor.as_str(), "scope.settlement.tharren");
    assert_eq!(updated.visibility, Visibility::Gm);
    assert_eq!(updated.body, json!({"text": "updated"}));
    assert_eq!(updated.label, "Updated");

    // Absent yields Ok(None); malformed id is a named refusal.
    assert!(
        store
            .get_lore_record("lore.entry.absent")
            .unwrap()
            .is_none()
    );
    let err = store.get_lore_record("lore").unwrap_err();
    assert_lore_error(
        err,
        r#"malformed lore id: invalid id "lore": expected exactly 3 dot-separated segments"#,
    );
}

#[test]
fn static_rows_immutable_evolving_mutate_freely() {
    let (_tmp, store) = fixture();
    add_entry(&store, "lore.entry.frozen", "static", Visibility::Player);
    add_entry(&store, "lore.entry.mutable", "evolving", Visibility::Player);

    // Mutating a static row fails with the named error, even with a
    // perfectly valid payload; the row is untouched.
    let err = store
        .update_lore_record(
            "lore.entry.frozen",
            "entry",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({"text": "sneaky edit"}),
            "Sneaky",
        )
        .unwrap_err();
    assert_lore_error(
        err,
        "lore record `lore.entry.frozen` is static-tier: immutable after materialization",
    );

    // The guard precedes new-field validation (review MINOR-2): even a
    // statically-invalid tier on a static row reports StaticImmutable,
    // never BadTier.
    let err = store
        .update_lore_record(
            "lore.entry.frozen",
            "entry",
            "mythic",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({"text": "bad tier too"}),
            "Sneaky",
        )
        .unwrap_err();
    assert_lore_error(
        err,
        "lore record `lore.entry.frozen` is static-tier: immutable after materialization",
    );

    let rec = store.get_lore_record("lore.entry.frozen").unwrap().unwrap();
    assert_eq!(rec.tier, LoreTier::Static);
    assert_eq!(rec.label, "Silver Key");

    // Evolving rows mutate freely.
    store
        .update_lore_record(
            "lore.entry.mutable",
            "entry",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({"text": "play changed it"}),
            "Mutable",
        )
        .unwrap();
    let rec = store
        .get_lore_record("lore.entry.mutable")
        .unwrap()
        .unwrap();
    assert_eq!(rec.label, "Mutable");

    // An evolving row may become static (then freezes); static → evolving
    // is refused by the guard (the row is static regardless of payload).
    store
        .update_lore_record(
            "lore.entry.mutable",
            "entry",
            "static",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({}),
            "Frozen now",
        )
        .unwrap();
    let err = store
        .update_lore_record(
            "lore.entry.mutable",
            "entry",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({}),
            "Unfreeze attempt",
        )
        .unwrap_err();
    assert_lore_error(
        err,
        "lore record `lore.entry.mutable` is static-tier: immutable after materialization",
    );

    // Updating a nonexistent record is a named refusal.
    let err = store
        .update_lore_record(
            "lore.entry.absent",
            "entry",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({}),
            "Ghost",
        )
        .unwrap_err();
    assert_lore_error(err, "lore record `lore.entry.absent` does not exist");
}

#[test]
fn scope_anchor_queries_exact_no_leaks() {
    let (_tmp, store) = fixture();
    store.declare_scope_kind("region", None, "Regions").unwrap();
    store
        .declare_scope_instance("scope.region.northmarch", "region", None, "Northmarch")
        .unwrap();
    add_entry(
        &store,
        "lore.entry.tharren-a",
        "evolving",
        Visibility::Player,
    );
    add_entry(&store, "lore.entry.tharren-b", "static", Visibility::Player);
    store
        .create_lore_record(
            "lore.entry.northmarch-x",
            "entry",
            "evolving",
            "scope.region.northmarch",
            Visibility::Player,
            &json!({}),
            "Northmarch lore",
        )
        .unwrap();

    // Exact per-anchor results, ordered by lore id (deterministic).
    let tharren = store
        .list_lore_by_scope("scope.settlement.tharren")
        .unwrap();
    assert_eq!(
        tharren.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["lore.entry.tharren-a", "lore.entry.tharren-b"]
    );
    let north = store.list_lore_by_scope("scope.region.northmarch").unwrap();
    assert_eq!(
        north.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["lore.entry.northmarch-x"]
    );

    // Unknown anchor: empty result, no leaks from other anchors.
    assert!(
        store
            .list_lore_by_scope("scope.region.nowhere")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn visibility_round_trips_and_gm_tag_filter() {
    let (_tmp, store) = fixture();
    add_entry(&store, "lore.entry.public", "evolving", Visibility::Player);
    add_entry(&store, "lore.entry.secret", "evolving", Visibility::Gm);

    // Visibility tags round-trip exactly (shared §1.6 representation).
    assert_eq!(
        store
            .get_lore_record("lore.entry.public")
            .unwrap()
            .unwrap()
            .visibility,
        Visibility::Player
    );
    assert_eq!(
        store
            .get_lore_record("lore.entry.secret")
            .unwrap()
            .unwrap()
            .visibility,
        Visibility::Gm
    );

    // GM-tagged record queryable via the GM-tag filter — secret lore is
    // PRESENT and tagged, never absent.
    let gm = store.list_lore_by_visibility(Visibility::Gm).unwrap();
    assert_eq!(
        gm.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["lore.entry.secret"]
    );

    // Player-visible records coexist alongside: still present, queryable
    // under their own tag, and returned by untagged tier listings.
    let player = store.list_lore_by_visibility(Visibility::Player).unwrap();
    assert_eq!(
        player.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["lore.entry.public"]
    );
    let both = store.list_lore_by_tier(LoreTier::Evolving).unwrap();
    assert_eq!(
        both.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["lore.entry.public", "lore.entry.secret"]
    );
}

#[test]
fn named_error_rejections_verbatim() {
    let (_tmp, store) = fixture();

    // Malformed lore id (§1.2 grammar failure).
    let err = store
        .create_lore_record(
            "lore.entry",
            "entry",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({}),
            "L",
        )
        .unwrap_err();
    assert_lore_error(
        err,
        r#"malformed lore id: invalid id "lore.entry": expected exactly 3 dot-separated segments"#,
    );

    // Registered-non-lore domain (identity check, NOT registry membership).
    let err = store
        .create_lore_record(
            "char.x.y",
            "entry",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({}),
            "L",
        )
        .unwrap_err();
    assert_lore_error(err, "lore id `char.x.y`: domain `char` is not `lore`");

    // Undeclared kind.
    let err = store
        .create_lore_record(
            "lore.entry.x",
            "beast",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({}),
            "L",
        )
        .unwrap_err();
    assert_lore_error(err, "lore `lore.entry.x`: kind `beast` is not declared");

    // Unknown tier.
    let err = store
        .create_lore_record(
            "lore.entry.x",
            "entry",
            "mythic",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({}),
            "L",
        )
        .unwrap_err();
    assert_lore_error(
        err,
        "unknown lore tier `mythic`: expected `static` or `evolving`",
    );

    // Unknown scope anchor (also covers malformed anchors: they cannot
    // match a stored scope instance id).
    let err = store
        .create_lore_record(
            "lore.entry.x",
            "entry",
            "evolving",
            "scope.settlement.nowhere",
            Visibility::Player,
            &json!({}),
            "L",
        )
        .unwrap_err();
    assert_lore_error(
        err,
        "lore `lore.entry.x`: unknown scope anchor `scope.settlement.nowhere`",
    );

    // Duplicate lore id (insert-only record ids, chronicle-append precedent).
    add_entry(
        &store,
        "lore.entry.silver-key",
        "evolving",
        Visibility::Player,
    );
    let err = store
        .create_lore_record(
            "lore.entry.silver-key",
            "entry",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Player,
            &json!({}),
            "L",
        )
        .unwrap_err();
    assert_lore_error(err, "lore record `lore.entry.silver-key` already exists");

    // Duplicate lore kind (insert-only declarations).
    let err = store.declare_lore_kind("entry", "Again").unwrap_err();
    assert_lore_error(err, "lore kind `entry` already declared");

    // Bad kind name — word-segment grammar (underscores ALLOWED, unlike
    // id slugs: `deep_lore` is valid, `deep-lore` is not).
    store.declare_lore_kind("deep_lore", "Underscored").unwrap();
    let err = store
        .declare_lore_kind("deep-lore", "Kebabbed")
        .unwrap_err();
    assert_lore_error(
        err,
        "invalid lore kind name `deep-lore`: expected `^[a-z][a-z0-9_]*$`",
    );
}

#[test]
fn list_queries_deterministic_order_and_tier_separation() {
    // QA gap-filler (T4 review): every existing list test inserted records
    // in the same order as their ascending ids, so insertion-order output
    // would pass. Insert in REVERSE id order across scopes/tiers/visibility
    // and prove all three list queries return ascending lore id, plus the
    // tier/visibility filters separate correctly with MULTIPLE records each.
    let (_tmp, store) = fixture();
    store.declare_scope_kind("region", None, "Regions").unwrap();
    store
        .declare_scope_instance("scope.region.northmarch", "region", None, "Northmarch")
        .unwrap();
    let add = |id: &str, scope: &str, tier: &str, vis: Visibility| {
        store
            .create_lore_record(id, "entry", tier, scope, vis, &json!({}), "L")
            .unwrap();
    };
    add(
        "lore.entry.zulu",
        "scope.settlement.tharren",
        "evolving",
        Visibility::Player,
    );
    add(
        "lore.entry.yankee",
        "scope.settlement.tharren",
        "static",
        Visibility::Gm,
    );
    add(
        "lore.entry.xray",
        "scope.region.northmarch",
        "evolving",
        Visibility::Gm,
    );
    add(
        "lore.entry.whiskey",
        "scope.settlement.tharren",
        "static",
        Visibility::Player,
    );

    let ids = |records: &[serious_tavern::store::LoreRecord]| {
        records
            .iter()
            .map(|r| r.id.as_str().to_string())
            .collect::<Vec<_>>()
    };
    // Scope listings: ascending id order (NOT insertion order), exact
    // per-anchor separation.
    assert_eq!(
        ids(&store
            .list_lore_by_scope("scope.settlement.tharren")
            .unwrap()),
        ["lore.entry.whiskey", "lore.entry.yankee", "lore.entry.zulu"]
    );
    assert_eq!(
        ids(&store.list_lore_by_scope("scope.region.northmarch").unwrap()),
        ["lore.entry.xray"]
    );
    // Tier filter: each tier returns exactly its records, multiple per
    // tier, ascending.
    assert_eq!(
        ids(&store.list_lore_by_tier(LoreTier::Static).unwrap()),
        ["lore.entry.whiskey", "lore.entry.yankee"]
    );
    assert_eq!(
        ids(&store.list_lore_by_tier(LoreTier::Evolving).unwrap()),
        ["lore.entry.xray", "lore.entry.zulu"]
    );
    // Visibility filter: GM-tagged query returns ONLY the gm records
    // (both tiers), player query only the player ones.
    assert_eq!(
        ids(&store.list_lore_by_visibility(Visibility::Gm).unwrap()),
        ["lore.entry.xray", "lore.entry.yankee"]
    );
    assert_eq!(
        ids(&store.list_lore_by_visibility(Visibility::Player).unwrap()),
        ["lore.entry.whiskey", "lore.entry.zulu"]
    );
}

#[test]
fn nested_json_body_round_trips_exactly() {
    // QA gap-filler (T4 review): existing coverage only round-trips flat
    // bodies. Bodies travel as JSON TEXT via serde_json::Value (nested
    // JSON serialized into the string column) — prove nested structures,
    // arrays, nulls, and non-ASCII survive create and update byte-exact
    // at the value level, with no residue from the previous body.
    let (_tmp, store) = fixture();
    let nested = json!({
        "tags": ["a", "b"],
        "meta": {"depth": {"level": 3, "flags": null}},
        "count": 42,
        "unicode": "héllo — wörld ✓",
        "empty": {},
    });
    store
        .create_lore_record(
            "lore.entry.nested",
            "entry",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Player,
            &nested,
            "Nested",
        )
        .unwrap();
    let rec = store
        .get_lore_record("lore.entry.nested")
        .unwrap()
        .expect("nested record present");
    assert_eq!(rec.body, nested);

    // Update replaces the body exactly (no merge, no residue of old keys).
    let nested2 = json!({"arr": [1, 2, {"deep": [true, false]}]});
    store
        .update_lore_record(
            "lore.entry.nested",
            "entry",
            "evolving",
            "scope.settlement.tharren",
            Visibility::Player,
            &nested2,
            "Nested 2",
        )
        .unwrap();
    let rec2 = store
        .get_lore_record("lore.entry.nested")
        .unwrap()
        .expect("record still present");
    assert_eq!(rec2.body, nested2);
    assert_eq!(rec2.label, "Nested 2");
}

#[test]
fn lore_tables_converge_on_open() {
    // ensure_lore_tables runs on create AND open (OQ-2 ruling B): a store
    // written through one handle is fully queryable through another.
    let tmp = TempStore::new("converge");
    {
        let store = tmp.create();
        store
            .declare_scope_kind("settlement", None, "Settlements")
            .unwrap();
        store
            .declare_scope_instance("scope.settlement.tharren", "settlement", None, "Tharren")
            .unwrap();
        store.declare_lore_kind("entry", "Entries").unwrap();
        add_entry(&store, "lore.entry.persist", "evolving", Visibility::Player);
    }
    let store = Store::open(tmp.path()).expect("Store::open");
    let rec = store
        .get_lore_record("lore.entry.persist")
        .unwrap()
        .expect("record persists across open");
    assert_eq!(rec.tier, LoreTier::Evolving);
    assert_eq!(rec.visibility, Visibility::Player);
}
