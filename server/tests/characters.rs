//! T2 integration suite (§4.1, task 0007): character records — single
//! table, two layers (immutable baseline archetypes + campaign records),
//! visibility-tagged secrets (§1.6), read-side tier composition
//! (references, not duplication — §1.1), the D4 immutability guard,
//! retirement via tombstone (§1.8), and the two-pass dangling report
//! (§1.2, retired ≠ missing). Every error path is a NAMED error.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;

use serious_tavern::characters::{
    CharacterError, Provenance, create_character, dangling_report, get_character, list_characters,
    retire_character, update_body_fields, update_state, update_stats,
};
use serious_tavern::ids::{EntityId, RefStatus};
use serious_tavern::rules::{Provenance as RuleProvenance, create_entry, create_module};
use serious_tavern::store::Store;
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
            "st-characters-{}-{}-{}.doltlite",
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
    EntityId::parse(raw).expect("valid character id")
}

/// Baseline archetype fixture (§4.1 layer 1): immutable content with the
/// full §4.1 body field-group shape + one gm- and one player-tagged
/// secret.
fn seed_archetype(store: &Store) -> EntityId {
    let id = id("char.npc.blacksmith");
    create_character(
        store,
        &id,
        "npc",
        Provenance::Baseline,
        None,
        "Blacksmith",
        &json!({
            "basics": { "name": "Old Smith", "age": 61 },
            "appearance_short": "burned hands, grey beard",
            "appearance_long": "tall, scarred, moves slowly",
            "attire": { "typical_ref": null, "current_outfit": null },
            "personality": "gruff but fair",
            "speech": "terse, tradesman slang",
            "interests": ["iron", "dogs"],
            "background": "forged for the garrison",
            "secrets": [
                { "text": "owes the guild a debt", "visibility": "gm" },
                { "text": "hides a broken blade", "visibility": "player" }
            ]
        }),
        &json!({}),
    )
    .expect("seed archetype");
    id
}

/// Campaign record fixture (§4.1 layer 2): references the baseline
/// archetype; stores only its own overrides + one gm secret.
fn seed_campaign(store: &Store, archetype: &EntityId) -> EntityId {
    let id = id("char.npc.amelia");
    create_character(
        store,
        &id,
        "npc",
        Provenance::Campaign,
        Some(archetype),
        "Amelia",
        &json!({
            "basics": { "name": "Amelia" },
            "secrets": [
                { "text": "amelia keeps a second blade", "visibility": "gm" }
            ]
        }),
        &json!({}),
    )
    .expect("seed campaign");
    id
}

/// Scope fixture for location refs (§3.3).
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("scope kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("scope instance");
}

/// Rules fixture so `rule.tracker.hp` resolves in the dangling report.
fn rules_fixture(store: &Store) {
    create_module(
        store,
        &id("rule.module.combat"),
        "Combat",
        &json!({}),
        RuleProvenance::Baseline,
    )
    .expect("rule module");
    create_entry(
        store,
        &id("rule.tracker.hp"),
        &id("rule.module.combat"),
        &json!({}),
        &[],
        RuleProvenance::Baseline,
    )
    .expect("rule entry");
}

/// Seed a row directly (bypassing the create gates — rules `seed_entry`
/// precedent) so its refs dangle: a location that was never declared and
/// a tracker that was never registered.
fn seed_dangling_row(store: &Store) {
    store
        .query(
            "INSERT INTO characters \
             (id, label, kind, provenance, archetype_ref, body, location, \
              health, status_flags, stats) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(id("char.npc.ghost").as_str().to_string()),
                Value::Text("Ghost".to_string()),
                Value::Text("npc".to_string()),
                Value::Text("campaign".to_string()),
                Value::Null,
                Value::Text("{}".to_string()),
                Value::Text(id("scope.region.gone").as_str().to_string()),
                Value::Null,
                Value::Null,
                Value::Text(json!({ "rule.tracker.ghost": 1 }).to_string()),
            ],
        )
        .expect("seed dangling row");
}

/// Whether the report names `raw` with `status`.
fn report_has(report: &serious_tavern::ids::DanglingReport, raw: &str, status: RefStatus) -> bool {
    report
        .entries
        .iter()
        .any(|e| e.id.as_str() == raw && e.status == status)
}

// --- 1. CRUD round-trip + ORDER BY id determinism -------------------------------

#[test]
fn crud_round_trip_and_order_by_id() {
    let ts = TempStore::new("crud");
    let store = ts.create();

    // Full-body standalone campaign record (§4.1 field groups + stats).
    let hero = id("char.pc.hero");
    let body = json!({
        "basics": { "name": "Hero", "age": 27 },
        "appearance_short": "short",
        "appearance_long": "long",
        "attire": { "typical_ref": null, "current_outfit": "traveling clothes" },
        "personality": "bold",
        "speech": "clear",
        "interests": ["fencing"],
        "background": "none yet",
        "secrets": [
            { "text": "hm", "visibility": "gm" },
            { "text": "hp", "visibility": "player" }
        ]
    });
    let stats = json!({ "rule.tracker.hp": 3 });
    create_character(
        &store,
        &hero,
        "pc",
        Provenance::Campaign,
        None,
        "Hero",
        &body,
        &stats,
    )
    .expect("create hero");
    // Created out of order to prove ORDER BY id determinism.
    create_character(
        &store,
        &id("char.npc.zed"),
        "npc",
        Provenance::Campaign,
        None,
        "Zed",
        &json!({}),
        &json!({}),
    )
    .expect("create zed");
    create_character(
        &store,
        &id("char.npc.arch"),
        "npc",
        Provenance::Baseline,
        None,
        "Arch",
        &json!({}),
        &json!({}),
    )
    .expect("create arch");

    // get round-trips every field (§4.1).
    let got = get_character(&store, &hero, None)
        .expect("get")
        .expect("present");
    assert_eq!(got.id, hero);
    assert_eq!(got.label, "Hero");
    assert_eq!(got.kind, "pc");
    assert_eq!(got.provenance, Provenance::Campaign);
    assert_eq!(got.archetype_ref, None);
    assert_eq!(got.body, body); // standalone: stored body reads back exactly
    assert_eq!(got.stats, stats);
    assert_eq!(got.location, None);
    assert_eq!(got.health, None);
    assert_eq!(got.status_flags, None);

    // Absent id: Ok(None), not an error.
    assert!(
        get_character(&store, &id("char.pc.nobody"), None)
            .expect("get absent")
            .is_none()
    );

    // list: ORDER BY id (deterministic), provenance filter.
    let all = list_characters(&store, None, None).expect("list all");
    let ids: Vec<String> = all.iter().map(|r| r.id.as_str().to_string()).collect();
    assert_eq!(ids, vec!["char.npc.arch", "char.npc.zed", "char.pc.hero"]);

    let campaign_only =
        list_characters(&store, Some(Provenance::Campaign), None).expect("list campaign");
    assert_eq!(campaign_only.len(), 2);
    let baseline_only =
        list_characters(&store, Some(Provenance::Baseline), None).expect("list baseline");
    assert_eq!(baseline_only.len(), 1);
    assert_eq!(baseline_only[0].id, id("char.npc.arch"));

    // Duplicate id: named refusal.
    match create_character(
        &store,
        &hero,
        "pc",
        Provenance::Campaign,
        None,
        "Hero",
        &json!({}),
        &json!({}),
    ) {
        Err(CharacterError::DuplicateCharacter { id }) => assert_eq!(id, hero.as_str()),
        other => panic!("expected DuplicateCharacter, got {other:?}"),
    }
}

// --- 2. visibility filtering (§1.6) ----------------------------------------------

#[test]
fn visibility_filters_secrets_by_audience() {
    let ts = TempStore::new("visibility");
    let store = ts.create();
    let arch = seed_archetype(&store);
    let camp = seed_campaign(&store, &arch);

    // GM view (audience None): everything present AND tagged (§1.1:
    // gm-only secrets are never absent by omission).
    let gm_view = get_character(&store, &camp, None)
        .expect("gm get")
        .expect("present");
    let secrets = gm_view.body["secrets"].as_array().expect("secrets array");
    assert_eq!(secrets.len(), 3); // archetype 2 + campaign 1, concatenated
    assert!(
        secrets
            .iter()
            .any(|s| s["text"] == "owes the guild a debt" && s["visibility"] == "gm")
    );

    // Player audience: only player-tagged secrets survive the filter.
    let player_view = get_character(&store, &camp, Some(Visibility::Player))
        .expect("player get")
        .expect("present");
    let secrets = player_view.body["secrets"]
        .as_array()
        .expect("secrets array");
    assert_eq!(secrets.len(), 1);
    assert_eq!(secrets[0]["text"], "hides a broken blade");
    assert_eq!(secrets[0]["visibility"], "player");

    // Explicit GM audience behaves like the None (GM) view.
    let gm_audience = get_character(&store, &camp, Some(Visibility::Gm)).expect("gm audience get");
    assert_eq!(
        gm_audience.expect("present").body["secrets"]
            .as_array()
            .expect("secrets")
            .len(),
        3
    );

    // Filtering is a view-layer concern: the baseline row keeps both
    // secrets at rest, and re-reading never loses them (§1.1).
    let arch_gm = get_character(&store, &arch, None)
        .expect("arch gm get")
        .expect("present");
    let arch_player = get_character(&store, &arch, Some(Visibility::Player))
        .expect("arch player get")
        .expect("present");
    assert_eq!(
        arch_gm.body["secrets"].as_array().expect("secrets").len(),
        2
    );
    assert_eq!(
        arch_player.body["secrets"]
            .as_array()
            .expect("secrets")
            .len(),
        1
    );
    let arch_gm_again = get_character(&store, &arch, None)
        .expect("arch gm re-get")
        .expect("present");
    assert_eq!(arch_gm, arch_gm_again);

    // The same filtering applies through list_characters (§1.6): the
    // GM view sees every composed secret; a player audience sees only
    // player-tagged ones. Counts are fixture-sourced and non-vacuous
    // (each player view is a strict subset of its GM view).
    let list_gm = list_characters(&store, None, None).expect("list gm");
    let camp_gm = list_gm.iter().find(|r| r.id == camp).expect("campaign row");
    assert_eq!(
        camp_gm.body["secrets"].as_array().expect("secrets").len(),
        3
    );
    let arch_gm_listed = list_gm
        .iter()
        .find(|r| r.id == arch)
        .expect("archetype row");
    assert_eq!(
        arch_gm_listed.body["secrets"]
            .as_array()
            .expect("secrets")
            .len(),
        2
    );
    let list_player = list_characters(&store, None, Some(Visibility::Player)).expect("list player");
    let camp_player = list_player
        .iter()
        .find(|r| r.id == camp)
        .expect("campaign row");
    let camp_player_secrets = camp_player.body["secrets"].as_array().expect("secrets");
    assert_eq!(camp_player_secrets.len(), 1);
    assert_eq!(camp_player_secrets[0]["visibility"], "player");
    let arch_player_listed = list_player
        .iter()
        .find(|r| r.id == arch)
        .expect("archetype row");
    assert_eq!(
        arch_player_listed.body["secrets"]
            .as_array()
            .expect("secrets")
            .len(),
        1
    );
}

// --- 3. layering: composition + no duplicate stored copy (D1/§1.1) ---------------

#[test]
fn layering_composes_archetype_with_campaign_overrides() {
    let ts = TempStore::new("layering");
    let store = ts.create();
    let arch = seed_archetype(&store);
    let camp = seed_campaign(&store, &arch);

    // Campaign read composes the tiers (D1): immutable groups come from
    // the archetype, campaign-stored keys override (shallow top-level),
    // secrets concatenate archetype-then-campaign.
    let view = get_character(&store, &camp, None)
        .expect("get")
        .expect("present");
    assert_eq!(view.body["appearance_long"], "tall, scarred, moves slowly"); // archetype group
    assert_eq!(view.body["personality"], "gruff but fair"); // untouched group survives
    assert_eq!(view.body["basics"], json!({ "name": "Amelia" })); // override wins (shallow)
    let secrets = view.body["secrets"].as_array().expect("secrets");
    assert_eq!(secrets.len(), 3);
    assert_eq!(secrets[0]["text"], "owes the guild a debt"); // archetype first
    assert_eq!(secrets[1]["text"], "hides a broken blade");
    assert_eq!(secrets[2]["text"], "amelia keeps a second blade"); // campaign last

    // NO duplicate stored copy (§1.1/D1): the archetype row reads back
    // exactly as seeded, and campaign writes leave it unchanged.
    let arch_before = get_character(&store, &arch, None)
        .expect("get arch")
        .expect("present");
    update_body_fields(
        &store,
        &camp,
        &json!({ "appearance_short": "amelia cut her hair" }),
    )
    .expect("patch campaign");
    update_stats(&store, &camp, &json!({ "rule.tracker.hp": 9 })).expect("stats campaign");
    let arch_after = get_character(&store, &arch, None)
        .expect("get arch")
        .expect("present");
    assert_eq!(arch_before, arch_after); // stored content byte-identical
    assert_eq!(
        arch_after.body["secrets"]
            .as_array()
            .expect("secrets")
            .len(),
        2
    );

    // The campaign row's own updates land on IT, composed on read.
    let view2 = get_character(&store, &camp, None)
        .expect("get")
        .expect("present");
    assert_eq!(view2.body["appearance_short"], "amelia cut her hair");
    assert_eq!(view2.stats, json!({ "rule.tracker.hp": 9 }));
    assert_eq!(
        view2.body["appearance_long"],
        "tall, scarred, moves slowly" // still composed
    );

    // Standalone campaign char (ref NULL) works with no composition.
    let solo = id("char.pc.solo");
    create_character(
        &store,
        &solo,
        "pc",
        Provenance::Campaign,
        None,
        "Solo",
        &json!({ "basics": { "name": "Solo" } }),
        &json!({}),
    )
    .expect("solo");
    let solo_view = get_character(&store, &solo, None)
        .expect("get solo")
        .expect("present");
    assert_eq!(solo_view.body, json!({ "basics": { "name": "Solo" } }));
}

// --- 4. immutability guard (D4) + retirement lifecycle -----------------------------

#[test]
fn baseline_rows_are_immutable_and_campaign_rows_update() {
    let ts = TempStore::new("immutability");
    let store = ts.create();
    let arch = seed_archetype(&store);
    scope_fixture(&store);

    // Every update path refuses baseline rows with the NAMED error.
    for attempt in [
        update_state(&store, &arch, None, None, None),
        update_stats(&store, &arch, &json!({})),
        update_body_fields(&store, &arch, &json!({})),
    ] {
        match attempt {
            Err(CharacterError::ImmutableBaseline { id }) => assert_eq!(id, arch.as_str()),
            other => panic!("expected ImmutableBaseline, got {other:?}"),
        }
    }

    // Campaign rows update fine: state, stats, body patches.
    let camp = seed_campaign(&store, &arch);
    let loc = id("scope.region.theland");
    update_state(
        &store,
        &camp,
        Some(&loc),
        Some(&json!({ "hp": 5 })),
        Some(&json!(["healthy"])),
    )
    .expect("update state");
    update_stats(&store, &camp, &json!({ "rule.tracker.hp": 7 })).expect("update stats");
    update_body_fields(&store, &camp, &json!({ "personality": "sharpened" })).expect("patch body");

    let view = get_character(&store, &camp, None)
        .expect("get")
        .expect("present");
    assert_eq!(view.location, Some(loc));
    assert_eq!(view.health, Some(json!({ "hp": 5 })));
    assert_eq!(view.status_flags, Some(vec!["healthy".to_string()]));
    assert_eq!(view.stats, json!({ "rule.tracker.hp": 7 }));
    assert_eq!(view.body["personality"], "sharpened"); // patch landed
    assert_eq!(
        view.body["appearance_long"],
        "tall, scarred, moves slowly" // archetype still composed
    );

    // Named refusals on the update surface.
    match update_state(&store, &id("char.pc.nobody"), None, None, None) {
        Err(CharacterError::UnknownCharacter { id }) => assert_eq!(id, "char.pc.nobody"),
        other => panic!("expected UnknownCharacter, got {other:?}"),
    }
    match update_state(&store, &camp, Some(&id("scope.region.gone")), None, None) {
        Err(CharacterError::UnknownLocation { location, .. }) => {
            assert_eq!(location, "scope.region.gone")
        }
        other => panic!("expected UnknownLocation, got {other:?}"),
    }
    match update_state(
        &store,
        &camp,
        None,
        None,
        Some(&json!({ "not": "an array" })),
    ) {
        Err(CharacterError::BadStatusFlags { .. }) => {}
        other => panic!("expected BadStatusFlags, got {other:?}"),
    }
    match update_state(&store, &camp, None, None, Some(&json!([1, 2]))) {
        Err(CharacterError::BadStatusFlags { .. }) => {}
        other => panic!("expected BadStatusFlags (non-string entries), got {other:?}"),
    }

    // retire_character is a baseline-row lifecycle op (D4): it works on
    // baseline rows too, and unknown ids refuse WITHOUT minting a
    // tombstone (§1.2: a ref to a never-existent id stays Missing).
    retire_character(&store, &arch, "test retire").expect("retire baseline");
    assert!(
        get_character(&store, &arch, None)
            .expect("get retired")
            .is_none()
    );
    match retire_character(&store, &id("char.pc.nobody"), "again") {
        Err(CharacterError::UnknownCharacter { .. }) => {}
        other => panic!("expected UnknownCharacter, got {other:?}"),
    }
}

// --- 5. two-pass dangling report (§1.2/§1.8: retired ≠ missing) -------------------

#[test]
fn dangling_report_separates_retired_from_missing() {
    let ts = TempStore::new("dangling");
    let store = ts.create();
    scope_fixture(&store);
    rules_fixture(&store);

    let arch = seed_archetype(&store);
    let camp = seed_campaign(&store, &arch);
    // Live refs: the campaign location resolves against the scope table
    // and its tracker against the ruleset.
    update_state(&store, &camp, Some(&id("scope.region.theland")), None, None).expect("location");
    update_stats(&store, &camp, &json!({ "rule.tracker.hp": 4 })).expect("stats");
    // A row seeded directly (gates bypassed) carries dangling refs: an
    // undeclared location + an unregistered tracker.
    seed_dangling_row(&store);

    // Retire the archetype: refs to it must report Retired, not Missing
    // (§1.8; the tombstone wins over the row set).
    retire_character(&store, &arch, "replaced").expect("retire");

    // Read side (compose_and_filter): a campaign row whose archetype_ref
    // was retired refuses with the NAMED UnknownArchetype error — the
    // report assertions below only cover the two-pass side.
    match get_character(&store, &camp, None) {
        Err(CharacterError::UnknownArchetype { id, archetype_ref }) => {
            assert_eq!(id, camp.as_str());
            assert_eq!(archetype_ref, arch.as_str());
        }
        other => panic!("expected UnknownArchetype on retired-archetype read, got {other:?}"),
    }

    let report = dangling_report(&store).expect("report");
    // Retired: the campaign record's archetype_ref points at a tombstone.
    assert!(report_has(
        &report,
        "char.npc.blacksmith",
        RefStatus::Retired
    ));
    // Missing: the seeded row's undeclared location + unregistered tracker.
    assert!(report_has(&report, "scope.region.gone", RefStatus::Missing));
    assert!(report_has(
        &report,
        "rule.tracker.ghost",
        RefStatus::Missing
    ));
    // Live refs never appear in the report.
    assert!(!report_has(
        &report,
        "scope.region.theland",
        RefStatus::Retired
    ));
    assert!(!report_has(
        &report,
        "scope.region.theland",
        RefStatus::Missing
    ));
    assert!(!report_has(&report, "rule.tracker.hp", RefStatus::Retired));
    assert!(!report_has(&report, "rule.tracker.hp", RefStatus::Missing));
    // Deterministic: repeated runs are identical (§1.2).
    assert_eq!(report, dangling_report(&store).expect("report 2"));
}

// --- 6. create/update gates reject with NAMED errors -------------------------------

#[test]
fn create_gates_reject_with_named_errors() {
    let ts = TempStore::new("rejections");
    let store = ts.create();
    let arch = seed_archetype(&store);
    let camp = seed_campaign(&store, &arch);

    // Empty label: refused FIRST in the create validation chain (the
    // record would otherwise satisfy every other gate).
    match create_character(
        &store,
        &id("char.pc.nolabel"),
        "pc",
        Provenance::Campaign,
        None,
        "",
        &json!({}),
        &json!({}),
    ) {
        Err(CharacterError::EmptyLabel { id }) => assert_eq!(id, "char.pc.nolabel"),
        other => panic!("expected EmptyLabel, got {other:?}"),
    }

    // Bad id domain (non-char): label is non-empty, so the domain check
    // is the first failure (EmptyLabel precedes it, dal.rs).
    match create_character(
        &store,
        &id("npc.hero.one"),
        "hero",
        Provenance::Campaign,
        None,
        "X",
        &json!({}),
        &json!({}),
    ) {
        Err(CharacterError::BadDomain { raw }) => assert_eq!(raw, "npc.hero.one"),
        other => panic!("expected BadDomain, got {other:?}"),
    }

    // Bad kind: not a word segment / disagrees with the id's kind segment.
    match create_character(
        &store,
        &id("char.npc.baddy"),
        "bad kind",
        Provenance::Campaign,
        None,
        "X",
        &json!({}),
        &json!({}),
    ) {
        Err(CharacterError::BadKind { .. }) => {}
        other => panic!("expected BadKind, got {other:?}"),
    }
    match create_character(
        &store,
        &id("char.npc.baddy"),
        "pc",
        Provenance::Campaign,
        None,
        "X",
        &json!({}),
        &json!({}),
    ) {
        Err(CharacterError::BadKind { .. }) => {}
        other => panic!("expected BadKind (kind mismatch), got {other:?}"),
    }

    // Bad stats keys: wrong domain / wrong kind / non-number value.
    for bad in [
        json!({ "char.stat.hp": 1 }),
        json!({ "rule.check.hp": 1 }),
        json!({ "rule.tracker.hp": "lots" }),
    ] {
        let err = create_character(
            &store,
            &id("char.pc.stats"),
            "pc",
            Provenance::Campaign,
            None,
            "X",
            &json!({}),
            &bad,
        )
        .expect_err("stats gate");
        assert!(
            matches!(
                err,
                CharacterError::BadStatKey { .. } | CharacterError::BadStatValue { .. }
            ),
            "unexpected {err:?}"
        );
    }

    // Invalid secret visibility string (named §1.6 refusal) + bad shape.
    match create_character(
        &store,
        &id("char.pc.secrets"),
        "pc",
        Provenance::Campaign,
        None,
        "X",
        &json!({ "secrets": [ { "text": "t", "visibility": "everyone" } ] }),
        &json!({}),
    ) {
        Err(CharacterError::BadVisibility { raw }) => assert_eq!(raw, "everyone"),
        other => panic!("expected BadVisibility, got {other:?}"),
    }
    match create_character(
        &store,
        &id("char.pc.secrets2"),
        "pc",
        Provenance::Campaign,
        None,
        "X",
        &json!({ "secrets": "nope" }),
        &json!({}),
    ) {
        Err(CharacterError::InvalidSecrets { .. }) => {}
        other => panic!("expected InvalidSecrets, got {other:?}"),
    }

    // Body must be a JSON object (field groups are top-level keys).
    match create_character(
        &store,
        &id("char.pc.arr"),
        "pc",
        Provenance::Campaign,
        None,
        "X",
        &json!([]),
        &json!({}),
    ) {
        Err(CharacterError::InvalidBody { .. }) => {}
        other => panic!("expected InvalidBody, got {other:?}"),
    }

    // archetype_ref gates: unknown id / non-baseline row.
    match create_character(
        &store,
        &id("char.npc.orphan"),
        "npc",
        Provenance::Campaign,
        Some(&id("char.npc.nobody")),
        "X",
        &json!({}),
        &json!({}),
    ) {
        Err(CharacterError::UnknownArchetype { archetype_ref, .. }) => {
            assert_eq!(archetype_ref, "char.npc.nobody")
        }
        other => panic!("expected UnknownArchetype, got {other:?}"),
    }
    match create_character(
        &store,
        &id("char.npc.fan"),
        "npc",
        Provenance::Campaign,
        Some(&camp),
        "X",
        &json!({}),
        &json!({}),
    ) {
        Err(CharacterError::NonBaselineArchetype { archetype_ref, .. }) => {
            assert_eq!(archetype_ref, camp.as_str())
        }
        other => panic!("expected NonBaselineArchetype, got {other:?}"),
    }

    // Update-surface gates: stats keys re-gate, secrets patches
    // re-validate visibility (D3).
    match update_stats(&store, &camp, &json!({ "char.stat.x": 1 })) {
        Err(CharacterError::BadStatKey { .. }) => {}
        other => panic!("expected BadStatKey on update, got {other:?}"),
    }
    match update_body_fields(
        &store,
        &camp,
        &json!({ "secrets": [ { "text": "t", "visibility": "everyone" } ] }),
    ) {
        Err(CharacterError::BadVisibility { .. }) => {}
        other => panic!("expected BadVisibility on patch, got {other:?}"),
    }
}
