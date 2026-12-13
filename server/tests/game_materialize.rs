//! T9 integration suite (§3 content source): game-pack materialization at
//! story creation — pack independence, pack-stage rejection BEFORE store
//! writes, manifest provenance (slug + content hash), dangling-ref
//! rejection, and dependency-driven entry ordering. Pack fixtures are
//! built in-test (hand-rolled, no tempfile dep — the TempParent/PackDir
//! patterns from campaign.rs / game_pack.rs, adapted to directories).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use serious_tavern::campaign::{
    CampaignError, CreationInput, Selections, create_story, manifest_get,
};
use serious_tavern::characters;
use serious_tavern::flow::FlowError;
use serious_tavern::ids::EntityId;
use serious_tavern::items;
use serious_tavern::orgs;
use serious_tavern::store::Store;
use serious_tavern::visibility;

/// Test-scoped temp parent dir: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule).
struct TempParent {
    path: PathBuf,
}

impl TempParent {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("st-gmat-{}-{}-{}", std::process::id(), label, n));
        fs::create_dir_all(&path).expect("create temp parent");
        TempParent { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempParent {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// The repo fixture baseline FOLDER (bootstrap takes the folder, §1.3).
fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/baseline")
}

// --- parameterizable pack fixture ----------------------------------------------

/// Write a minimal VALID game pack under `<games_dir>/<slug>`. Every
/// content id derives from the slug (and the scope `kind`), so two packs
/// built with different slugs are disjoint by construction — test 1's
/// independence assertions rely on that, not on coincidence. The pack is
/// materializable end-to-end: rule entry ids carry a registered kind
/// segment (`rule.check.*`), the lore anchor resolves in-pack, and the
/// manifest inventories all eight content files.
fn write_pack(games_dir: &Path, slug: &str, kind: &str) {
    let dir = games_dir.join(slug);
    fs::create_dir_all(&dir).expect("create pack dir");
    let scope_id = format!("scope.{kind}.{slug}");
    let files: [(&str, serde_json::Value); 8] = [
        (
            "calendar.json",
            json!({
                "calendars": [{
                    "cal_id": format!("cal.standard.{slug}"),
                    "structure": {
                        "name": "Test Cal",
                        "epochs": [{"name": "Dawn Age", "start_day": 0}],
                        "week_length": 1,
                        "week_names": ["day"],
                        "months": [{"name": "m1", "length": 10}],
                        "day_label": "day",
                        "festivals": []
                    }
                }]
            }),
        ),
        (
            "lore.json",
            json!({
                "lore": [{
                    "id": format!("lore.root.{slug}"),
                    "kind": "world",
                    "tier": "static",
                    "scope_anchor": scope_id,
                    "visibility": "gm",
                    "body": {},
                    "label": "Test lore"
                }]
            }),
        ),
        (
            "rules.json",
            json!({
                "modules": [{"module_id": format!("rule.mod.{slug}"), "label": "Core", "body": {}}],
                "entries": [{
                    "entry_id": format!("rule.check.{slug}"),
                    "module_id": format!("rule.mod.{slug}"),
                    "kind": "check",
                    "refs": [],
                    "body": {}
                }]
            }),
        ),
        (
            "events.json",
            json!({
                "events": [{
                    "event_id": format!("event.story.{slug}"),
                    "scope_anchor": scope_id,
                    "scheduled_day": 5,
                    "window_start": null,
                    "window_end": null,
                    "player_agreed": false,
                    "undecided": false,
                    "world_event": false,
                    "visibility": "player",
                    "prereqs": [],
                    "resource_reqs": []
                }]
            }),
        ),
        (
            "scope.json",
            json!({
                "kinds": [{"kind": kind, "parent_kind": null, "label": "Region"}],
                "instances": [{"id": scope_id, "kind": kind, "parent": null, "label": "HQ"}]
            }),
        ),
        (
            "characters.json",
            json!({
                "characters": [
                    {
                        "id": format!("char.npc.{slug}"),
                        "label": "Test archetype",
                        "kind": "npc",
                        "body": {}
                    },
                    {
                        "id": format!("char.pc.{slug}"),
                        "label": "Second archetype",
                        "kind": "pc",
                        "body": {}
                    }
                ]
            }),
        ),
        (
            "orgs.json",
            json!({
                "orgs": [{
                    "id": format!("org.faction.{slug}"),
                    "label": "Test guild",
                    "kind": "faction",
                    "body": {},
                    // Members are deliberately NON-alphabetical (pc
                    // before npc): the verbatim-order pin in
                    // baseline_content_materialized must fail if
                    // anything ever sorts membership (§4.3).
                    "members": [format!("char.pc.{slug}"), format!("char.npc.{slug}")],
                    "cohesion_level": "cohesive",
                    "stock": [{"item_ref": format!("item.catalog.{slug}"), "qty": 1}],
                    "scope_anchor": scope_id
                }]
            }),
        ),
        (
            "items.json",
            json!({
                "items": [{
                    "catalog_id": format!("item.catalog.{slug}"),
                    "name": "Test item",
                    "description": "",
                    "category": "",
                    "resclass_ref": null,
                    "properties": {}
                }]
            }),
        ),
    ];
    for (name, value) in files {
        fs::write(dir.join(name), value.to_string()).expect("write pack file");
    }
    fs::write(
        dir.join("game.json"),
        json!({
            "slug": slug,
            "version": 1,
            "content": [
                "calendar.json",
                "lore.json",
                "rules.json",
                "events.json",
                "scope.json",
                "characters.json",
                "orgs.json",
                "items.json"
            ]
        })
        .to_string(),
    )
    .expect("write pack manifest");
}

/// Creation input selecting `<slug>`'s pack (ids derived like `write_pack`).
fn make_input(story_id: &str, slug: &str) -> CreationInput {
    CreationInput {
        story_id: story_id.to_string(),
        name: "Test Story".to_string(),
        selections: Selections {
            game: slug.to_string(),
            ruleset: format!("rule.mod.{slug}"),
            prompt_config: "default".to_string(),
            calendar_module: format!("cal.standard.{slug}"),
            scene_tracker: "embedded".to_string(),
        },
        start_message: "It begins.".to_string(),
    }
}

/// One column of a query as sorted strings (deterministic comparisons).
fn column(store: &Store, sql: &str) -> Vec<String> {
    let mut values: Vec<String> = store
        .query(sql, &[])
        .expect("query")
        .into_iter()
        .map(|row| {
            row.get(0)
                .and_then(|v| v.as_str())
                .expect("text cell")
                .to_string()
        })
        .collect();
    values.sort();
    values
}

/// Story-branch names currently in the store (main excluded by the store
/// layer — the same enumeration the cleanup assertions lean on).
fn story_names(store: &Store) -> Vec<String> {
    store
        .list_story_branches()
        .expect("list branches")
        .into_iter()
        .map(|b| b.name)
        .collect()
}

/// The shared DB file under the story root (campaign.rs convention).
fn db_path(parent: &TempParent) -> PathBuf {
    parent.path().join("stories.doltlite")
}

/// Assert the pack-rejection acceptance: no story writes at all. Bootstrap
/// runs before the pack stage and always creates the shared DB, so the
/// guarantee is that it holds NO story branches — the pack stage fails
/// before any branch is cut.
fn assert_no_branches(parent: &TempParent) {
    let db = db_path(parent);
    if db.exists() {
        let store = Store::open(&db).expect("open store");
        assert!(story_names(&store).is_empty(), "no story branch left");
    }
}

/// Test 1 (§3 acceptance): story X from pack A + story Y from pack B — both
/// succeed; each branch sees ONLY its own content (ids are slug-derived, so
/// disjoint by construction), and main keeps zero content rows:
/// materialization never leaks across stories or onto main.
#[test]
fn two_packs_independent() {
    let parent = TempParent::new("two-packs");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    write_pack(&games, "beta", "settlement");

    let a = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    )
    .expect("create alpha story");
    assert_eq!(
        column(&a.store, "SELECT lore_id FROM lore_records"),
        vec!["lore.root.alpha"]
    );
    assert_eq!(
        column(&a.store, "SELECT entry_id FROM rule_entries"),
        vec!["rule.check.alpha"]
    );
    assert_eq!(
        column(&a.store, "SELECT instance_id FROM scope_instances"),
        vec!["scope.region.alpha"]
    );
    assert_eq!(
        column(&a.store, "SELECT cal_id FROM cal_declarations"),
        vec!["cal.standard.alpha"]
    );
    drop(a);

    let b = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-beta", "beta"),
    )
    .expect("create beta story");
    assert_eq!(
        column(&b.store, "SELECT lore_id FROM lore_records"),
        vec!["lore.root.beta"]
    );
    assert_eq!(
        column(&b.store, "SELECT entry_id FROM rule_entries"),
        vec!["rule.check.beta"]
    );
    assert_eq!(
        column(&b.store, "SELECT instance_id FROM scope_instances"),
        vec!["scope.settlement.beta"]
    );
    assert_eq!(
        column(&b.store, "SELECT cal_id FROM cal_declarations"),
        vec!["cal.standard.beta"]
    );
    // Each story's manifest records its own pack.
    assert_eq!(
        manifest_get(&b.store, "selections.game")
            .expect("get")
            .as_deref(),
        Some("beta")
    );
    drop(b);

    // main carries no content rows: both materializations stayed on story
    // branches (no cross-contamination onto the shared trunk).
    let store = Store::open(&db_path(&parent)).expect("open store");
    store.checkout("main").expect("checkout main");
    for sql in [
        "SELECT lore_id FROM lore_records",
        "SELECT entry_id FROM rule_entries",
        "SELECT instance_id FROM scope_instances",
        "SELECT cal_id FROM cal_declarations",
        "SELECT catalog_id FROM item_catalog",
        "SELECT id FROM characters",
        "SELECT org_id FROM orgs",
    ] {
        assert!(column(&store, sql).is_empty(), "main leaked: {sql}");
    }
}

/// Test 2 (§3 acceptance): a ruleset selection that is not a module of the
/// selected pack fails with a NAMED pack-stage error, and no story branch
/// exists afterwards (the pack stage precedes every store write — D3).
#[test]
fn invalid_ruleset_rejected_before_writes() {
    let parent = TempParent::new("invalid-ruleset");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    let mut input = make_input("story-alpha", "alpha");
    input.selections.ruleset = "rule.mod.absent".to_string();

    let err = match create_story(parent.path(), &fixture_dir(), &games, &input) {
        Ok(_) => panic!("ruleset not in pack must fail"),
        Err(e) => e,
    };
    assert!(
        matches!(
            &err,
            CampaignError::Flow(FlowError::StageFailed { step, message })
                if *step == "pack" && message.contains("not a rule module")
        ),
        "expected named pack-stage rejection, got {err}"
    );
    assert_no_branches(&parent);
}

/// Test 3 (D5): the manifest records the pack provenance —
/// `selections.game` = the slug and `story.game_hash` = a 64-hex content
/// hash; two creations from the same pack bytes record the SAME hash.
#[test]
fn manifest_records_game() {
    let parent = TempParent::new("manifest-game");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");

    let a = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-a", "alpha"),
    )
    .expect("create a");
    assert_eq!(
        manifest_get(&a.store, "selections.game")
            .expect("get")
            .as_deref(),
        Some("alpha")
    );
    let hash_a = manifest_get(&a.store, "story.game_hash")
        .expect("get")
        .expect("game_hash row");
    assert_eq!(hash_a.len(), 64, "content hash is 64 hex chars: {hash_a}");
    assert!(
        hash_a.chars().all(|c| c.is_ascii_hexdigit()),
        "content hash is hex: {hash_a}"
    );
    drop(a);

    let b = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-b", "alpha"),
    )
    .expect("create b");
    let hash_b = manifest_get(&b.store, "story.game_hash")
        .expect("get")
        .expect("game_hash row");
    assert_eq!(hash_a, hash_b, "same pack bytes → same content hash");
}

/// Test 4 (§3 acceptance): a pack with one unresolved ref (lore anchored at
/// a scope instance the pack never declares) fails creation at the pack
/// stage with the rendered dangling report; no branch is left.
#[test]
fn dangling_pack_rejected() {
    let parent = TempParent::new("dangling");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    // Corrupt the lore file: anchor a scope instance absent from the pack.
    let lore = json!({
        "lore": [{
            "id": "lore.root.alpha",
            "kind": "world",
            "tier": "static",
            "scope_anchor": "scope.region.absent",
            "visibility": "gm",
            "body": {},
            "label": "Dangling lore"
        }]
    });
    fs::write(games.join("alpha").join("lore.json"), lore.to_string()).expect("corrupt lore file");

    let err = match create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    ) {
        Ok(_) => panic!("dangling pack must fail"),
        Err(e) => e,
    };
    let message = match &err {
        CampaignError::Flow(FlowError::StageFailed { step, message }) if *step == "pack" => {
            message.clone()
        }
        other => panic!("expected pack-stage rejection, got {other}"),
    };
    assert!(
        message.contains("unresolved references"),
        "report names the failure: {message}"
    );
    assert!(
        message.contains("scope.region.absent"),
        "report names the dangling ref: {message}"
    );
    assert_no_branches(&parent);
}

/// Test 5 (dependency order): an entry whose ref points at an entry defined
/// LATER in the pack file still materializes — entries are created in
/// dependency (topological) order, not file order (file order would hit a
/// dangling-ref gate at create_entry).
#[test]
fn entry_ordering() {
    let parent = TempParent::new("entry-ordering");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    // Rewrite rules.json: `first` (listed FIRST) refs `second` (listed LAST).
    let rules = json!({
        "modules": [{"module_id": "rule.mod.alpha", "label": "Core", "body": {}}],
        "entries": [
            {
                "entry_id": "rule.check.first",
                "module_id": "rule.mod.alpha",
                "kind": "check",
                "refs": ["rule.check.second"],
                "body": {}
            },
            {
                "entry_id": "rule.check.second",
                "module_id": "rule.mod.alpha",
                "kind": "check",
                "refs": [],
                "body": {}
            }
        ]
    });
    fs::write(games.join("alpha").join("rules.json"), rules.to_string())
        .expect("rewrite rules file");

    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    )
    .expect("topo-ordered entries materialize");
    assert_eq!(
        column(&created.store, "SELECT entry_id FROM rule_entries"),
        vec!["rule.check.first", "rule.check.second"]
    );
}

/// Test 2b (T9 review finding): the `cal.*` selection branch — a
/// calendar_module that is not a calendar of the selected pack fails at
/// the pack stage with the named rejection, and no branch is left.
#[test]
fn invalid_calendar_module_rejected() {
    let parent = TempParent::new("invalid-cal");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    let mut input = make_input("story-alpha", "alpha");
    input.selections.calendar_module = "cal.standard.absent".to_string();

    let err = match create_story(parent.path(), &fixture_dir(), &games, &input) {
        Ok(_) => panic!("calendar_module not in pack must fail"),
        Err(e) => e,
    };
    assert!(
        matches!(
            &err,
            CampaignError::Flow(FlowError::StageFailed { step, message })
                if *step == "pack" && message.contains("not a calendar")
        ),
        "expected named pack-stage rejection, got {err}"
    );
    assert_no_branches(&parent);
}

/// Test 2c (brief D1): selecting a pack whose directory does not exist
/// fails with the named game-pack error at the pack stage (before any
/// store write).
#[test]
fn missing_pack_rejected() {
    let parent = TempParent::new("missing-pack");
    let games = parent.path().join("games");
    fs::create_dir_all(&games).expect("games dir");
    // No `alpha` pack directory on disk.
    let err = match create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    ) {
        Ok(_) => panic!("missing pack must fail"),
        Err(e) => e,
    };
    let message = match &err {
        CampaignError::Flow(FlowError::StageFailed { step, message }) if *step == "pack" => {
            message.clone()
        }
        other => panic!("expected pack-stage rejection, got {other}"),
    };
    assert!(
        message.contains("game pack error"),
        "named game-pack error surfaces: {message}"
    );
    assert_no_branches(&parent);
}

// --- T8: §4 baseline content materialization ------------------------------------

/// Parse an entity id or panic (test convenience — all ids here are
/// well-formed by construction).
fn entity_id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid entity id")
}

/// T8 (D5.1 + D5.2): §4 baseline content materializes into the story
/// store at creation — item catalog rows, character rows, org rows —
/// each with Baseline provenance, verbatim membership order, correct
/// stock mapping (item_ref + qty), and the T6 asset defaults
/// (NULL/'[]'). The org's cross-refs ARE the D5.2 order pin: org
/// membership is existence-gated against live chars and stock against
/// item_catalog, so a wrong materialization order (orgs before
/// chars/items) would hit the store's named refusals and fail
/// creation — success proves items → characters → orgs.
#[test]
fn baseline_content_materialized() {
    let parent = TempParent::new("baseline-content");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");

    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    )
    .expect("cross-referencing pack materializes");
    let store = &created.store;

    // Item catalog: row present, Baseline provenance (D5.1).
    let item = items::get_catalog_item(store, &entity_id("item.catalog.alpha"))
        .expect("get item")
        .expect("catalog row materialized");
    assert_eq!(item.provenance, items::Provenance::Baseline);
    assert_eq!(item.name, "Test item");

    // Characters: both pack chars present, Baseline provenance, body/
    // stats as stored, asset fields at defaults (D5.1: NULL/'[]').
    for (id, label, kind) in [
        ("char.npc.alpha", "Test archetype", "npc"),
        ("char.pc.alpha", "Second archetype", "pc"),
    ] {
        let rec = characters::get_character(store, &entity_id(id), None)
            .expect("get character")
            .expect("character row materialized");
        assert_eq!(rec.provenance, characters::Provenance::Baseline);
        assert_eq!(rec.label, label);
        assert_eq!(rec.kind, kind);
        assert_eq!(rec.archetype_ref, None);
        assert_eq!(rec.body, json!({}));
        assert_eq!(rec.stats, json!({}));
        assert_eq!(rec.location, None);
        assert_eq!(rec.health, None);
        assert_eq!(rec.status_flags, None);
        assert_eq!(rec.avatar_ref, None);
        assert_eq!(rec.portrait_ref, None);
        assert!(rec.voice_refs.is_empty());
    }

    // Org: Baseline provenance, membership order VERBATIM (pc before
    // npc — the fixture is deliberately NON-alphabetical, so any
    // sorting implementation fails this pin; array order IS membership
    // order, §4.3), stock mapping (item_ref + qty), scope_ref ←
    // scope_anchor, cohesion_level passthrough, purpose empty,
    // visibility the T8 ruling (player), structure default (packs
    // carry no structure data yet).
    let org = orgs::get_org(store, &entity_id("org.faction.alpha"), None)
        .expect("get org")
        .expect("org row materialized");
    assert_eq!(org.provenance, orgs::Provenance::Baseline);
    assert_eq!(
        org.membership,
        vec![entity_id("char.pc.alpha"), entity_id("char.npc.alpha")],
        "membership order verbatim (fixture deliberately NON-alphabetical)"
    );
    assert_eq!(
        org.cohesion_inputs.stock,
        vec![orgs::StockItem {
            item_ref: entity_id("item.catalog.alpha"),
            qty: 1
        }],
        "stock mapping: item_ref + qty"
    );
    assert_eq!(org.cohesion_level, "cohesive");
    assert_eq!(org.scope_ref, Some(entity_id("scope.region.alpha")));
    assert_eq!(org.purpose, "");
    assert_eq!(org.visibility, visibility::Visibility::Player);
    assert_eq!(org.structure, orgs::OrgStructure::default());
    assert_eq!(org.archetype_ref, None);
}

/// T8 (D5.3): dangling fatality unchanged for the new ref classes — an
/// org MEMBER ref to a char NOT in the pack rejects creation at the
/// pack stage with the rendered dangling report, and NO story branch
/// survives (the pack stage is pre-branch; T7's cross-file refs feed
/// the same report).
#[test]
fn dangling_member_rejected() {
    let parent = TempParent::new("dangling-member");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    // Rewrite orgs.json: membership refs a char absent from the pack.
    let orgs_file = json!({
        "orgs": [{
            "id": "org.faction.alpha",
            "label": "Test guild",
            "kind": "faction",
            "body": {},
            "members": ["char.npc.alpha", "char.npc.absent"],
            "cohesion_level": "cohesive",
            "stock": [{"item_ref": "item.catalog.alpha", "qty": 1}],
            "scope_anchor": "scope.region.alpha"
        }]
    });
    fs::write(games.join("alpha").join("orgs.json"), orgs_file.to_string())
        .expect("corrupt orgs file");

    let err = match create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    ) {
        Ok(_) => panic!("dangling member must fail"),
        Err(e) => e,
    };
    let message = match &err {
        CampaignError::Flow(FlowError::StageFailed { step, message }) if *step == "pack" => {
            message.clone()
        }
        other => panic!("expected pack-stage rejection, got {other}"),
    };
    assert!(
        message.contains("unresolved references"),
        "report names the failure: {message}"
    );
    assert!(
        message.contains("char.npc.absent"),
        "report names the dangling ref: {message}"
    );
    assert_no_branches(&parent);
}

/// T8 (D5.4): manifest pins — `story.game_hash` present post-creation
/// (the pack-content provenance row; NO new baseline-provenance rows
/// are added, D2), and every materialized §4 row reads back as
/// Baseline provenance.
#[test]
fn manifest_pins_baseline() {
    let parent = TempParent::new("manifest-baseline");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");

    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    )
    .expect("create story");

    let hash = manifest_get(&created.store, "story.game_hash")
        .expect("get")
        .expect("game_hash row");
    assert_eq!(hash.len(), 64, "content hash is 64 hex chars: {hash}");

    let item = items::get_catalog_item(&created.store, &entity_id("item.catalog.alpha"))
        .expect("get item")
        .expect("catalog row");
    assert_eq!(item.provenance, items::Provenance::Baseline);
    let character = characters::get_character(&created.store, &entity_id("char.npc.alpha"), None)
        .expect("get character")
        .expect("character row");
    assert_eq!(character.provenance, characters::Provenance::Baseline);
    let org = orgs::get_org(&created.store, &entity_id("org.faction.alpha"), None)
        .expect("get org")
        .expect("org row");
    assert_eq!(org.provenance, orgs::Provenance::Baseline);
}
