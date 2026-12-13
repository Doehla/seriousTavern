//! T10 expressiveness suite (§3.7, task 0006): pins that every §3
//! subsystem maps onto the §1 foundations — no parallel mechanisms. One
//! test per §3.7 mapping bullet, plus the T9-QA carry pins (topological
//! cycle naming, lore tier pass-through). The cycle test doubles as the
//! mid-materialization-failure pin (brief D3 bullet 3): creation fails
//! inside materialize_pack after partial writes — the only
//! content-triggerable seam without a fault-injection API — and asserts
//! branch cleanup. Helpers are duplicated from game_materialize.rs —
//! integration-test crates do not share helpers (repo precedent).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use serious_tavern::calendar::Date;
use serious_tavern::campaign::{CreationInput, Selections, create_story, manifest_get};
use serious_tavern::chronicle::append as chronicle_append;
use serious_tavern::chronicle::{ChronicleRecord, Provenance};
use serious_tavern::ids::{BUILTIN_DOMAINS, DomainRegistry, EntityId, IdError};
use serious_tavern::store::{
    EventRecord, Store, Visibility, create_event, get_event, list_events_scheduled_between,
};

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
            std::env::temp_dir().join(format!("st-expr-{}-{}-{}", std::process::id(), label, n));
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

// --- parameterizable pack fixture (duplicated from game_materialize.rs) --------

/// Write a minimal VALID game pack under `<games_dir>/<slug>`. Every
/// content id derives from the slug (and the scope `kind`), so two packs
/// built with different slugs are disjoint by construction. The lore
/// `records` and the scope `instances` are parameters so the QA-carry pins
/// can vary them (evolving tier, dependency cycles); the common case uses
/// [`write_pack`], which fixes a static lore record and a single root
/// instance.
fn build_pack(
    games_dir: &Path,
    slug: &str,
    kind: &str,
    lore: serde_json::Value,
    instances: serde_json::Value,
) {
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
        ("lore.json", json!({ "lore": lore })),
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
                "instances": instances
            }),
        ),
        (
            "characters.json",
            json!({
                "characters": [{
                    "id": format!("char.npc.{slug}"),
                    "label": "Test archetype",
                    "kind": "npc",
                    "body": {}
                }]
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
                    "members": [format!("char.npc.{slug}")],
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

/// Default lore contents: one static GM record anchored at the pack's root
/// scope instance (the shape every mapping test uses).
fn default_lore(slug: &str, kind: &str) -> serde_json::Value {
    json!([{
        "id": format!("lore.root.{slug}"),
        "kind": "world",
        "tier": "static",
        "scope_anchor": format!("scope.{kind}.{slug}"),
        "visibility": "gm",
        "body": {},
        "label": "Test lore"
    }])
}

/// Default scope contents: one root instance of `kind` (no parent).
fn default_instances(slug: &str, kind: &str) -> serde_json::Value {
    json!([{
        "id": format!("scope.{kind}.{slug}"),
        "kind": kind,
        "parent": null,
        "label": "HQ"
    }])
}

/// The common-case pack: [`build_pack`] with the default lore and scope
/// contents (static tier, single root instance).
fn write_pack(games_dir: &Path, slug: &str, kind: &str) {
    build_pack(
        games_dir,
        slug,
        kind,
        default_lore(slug, kind),
        default_instances(slug, kind),
    )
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

/// Every table in the store (the "no parallel mechanism" census).
fn tables(store: &Store) -> BTreeSet<String> {
    store
        .query("SELECT name FROM sqlite_master WHERE type='table'", &[])
        .expect("query")
        .into_iter()
        .map(|row| {
            row.get(0)
                .and_then(|v| v.as_str())
                .expect("text cell")
                .to_string()
        })
        .collect()
}

/// Recursively collect file paths under `root`, relative to it.
/// Walk `root` recursively, collecting every FILE path relative to
/// `root` (the original walk root — recursion keeps it stable so
/// nested entries never flatten to bare names).
fn collect_files(root: &Path, out: &mut Vec<PathBuf>) {
    collect_into(root, root, out);
}

fn collect_into(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_into(&path, root, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_path_buf());
        }
    }
}

/// The shared DB file under the story root (campaign.rs convention).
fn db_path(parent: &TempParent) -> PathBuf {
    parent.path().join("stories.doltlite")
}

/// Assert the store holds NO story branches (the creation-failure cleanup
/// guarantee; the DB itself always exists after bootstrap).
fn assert_no_branches(parent: &TempParent) {
    let db = db_path(parent);
    if db.exists() {
        let store = Store::open(&db).expect("open store");
        assert!(
            store
                .list_story_branches()
                .expect("list branches")
                .is_empty(),
            "no story branch left"
        );
    }
}

/// A calendar day from a day number (§3.7 date pins are day numbers).
fn day(n: i64) -> Date {
    Date::try_from_day_number(n).expect("valid day")
}

/// An event record builder mirroring `events.rs::ev`: tests override only
/// the fields they exercise. Stored events need a live scope anchor
/// (`create_event` validates it, §3.5), so id and anchor are parameters.
fn event_with(event_id: &str, anchor: &str, visibility: Visibility) -> EventRecord {
    EventRecord {
        event_id: EntityId::parse(event_id).expect("parse"),
        scope_anchor: EntityId::parse(anchor).expect("parse"),
        scheduled_date: day(5),
        window_start: None,
        window_end: None,
        player_agreed: false,
        undecided: false,
        world_event: false,
        visibility,
        prereqs: vec![],
        resource_reqs: vec![],
    }
}

// --- §3.7 mapping 1: IDs --------------------------------------------------------

/// §3.7 "IDs": every §3 record type uses the §1.2 grammar with a
/// registered domain; `loc` stays registered-but-unused (locations are
/// scope instances, §3.3); unregistered domains are rejected.
#[test]
fn ids_use_registered_domain_grammar() {
    for domain in [
        "cal", "lore", "pred", "resclass", "rule", "scope", "event", "loc",
    ] {
        assert!(
            BUILTIN_DOMAINS.contains(&domain),
            "{domain} must be registered (§1.2)"
        );
    }
    // No count pin here: the ids module owns the 19-domain count pin
    // (server/src/ids/tests.rs); this test's concern is §3 domain membership.
    for raw in [
        "lore.root.testgame",
        "rule.mod.core",
        "rule.check.first",
        "scope.region.hq",
        "event.story.opening",
        "cal.standard.testcal",
        "pred.state.temperature",
        "resclass.food.grain",
        "loc.place.old-keep",
    ] {
        assert!(
            EntityId::parse(raw).is_ok(),
            "parses under the §1.2 grammar: {raw}"
        );
    }
    // Negative: registration layers on top of grammar-only parse (§1.2) —
    // an unregistered domain is rejected by the registry, named.
    let registry = DomainRegistry::with_builtins();
    let id = EntityId::parse("dragon.here.x").expect("grammar-valid id");
    let err = registry
        .validate(&id)
        .expect_err("unregistered domain must fail validation");
    assert!(
        matches!(err, IdError::UnregisteredDomain { .. }),
        "named unregistered-domain error, got {err}"
    );
}

// --- §3.7 mapping 2: materialization --------------------------------------------

/// §3.7 "Materialization": the selected pack materializes into the story
/// AT CREATION (§1.3/§1.4) and baseline provenance is recorded in the
/// manifest (§1.8) — every §3 content family has rows on the branch.
#[test]
fn baseline_materializes_at_creation() {
    let parent = TempParent::new("materialize");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    )
    .expect("create story");
    let store = &created.store;
    for key in [
        "baseline.version",
        "baseline.content_hash",
        "story.branch_point",
    ] {
        assert!(
            manifest_get(store, key).expect("get").is_some(),
            "{key} recorded in the manifest"
        );
    }
    assert_eq!(
        column(store, "SELECT lore_id FROM lore_records"),
        vec!["lore.root.alpha"]
    );
    assert_eq!(
        column(store, "SELECT module_id FROM rule_modules"),
        vec!["rule.mod.alpha"]
    );
    assert_eq!(
        column(store, "SELECT entry_id FROM rule_entries"),
        vec!["rule.check.alpha"]
    );
    assert_eq!(
        column(store, "SELECT instance_id FROM scope_instances"),
        vec!["scope.region.alpha"]
    );
    assert_eq!(
        column(store, "SELECT cal_id FROM cal_declarations"),
        vec!["cal.standard.alpha"]
    );
}

// --- §3.7 mapping 3: storage -----------------------------------------------------

/// §3.7 "Storage": ALL §3 data lives in the single DoltLite campaign
/// store (§1.7) — after creation the story root holds the one shared DB
/// (plus the input pack fixtures), no side files, no second store; every
/// §3 table lives inside it.
#[test]
fn single_store_no_parallel_storage() {
    let parent = TempParent::new("single-store");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    )
    .expect("create story");
    drop(created);

    assert!(db_path(&parent).exists(), "the shared DB exists");
    let mut files = Vec::new();
    collect_files(parent.path(), &mut files);
    let stray: Vec<&PathBuf> = files
        .iter()
        .filter(|p| {
            **p != Path::new("stories.doltlite")
                // doltlite's single-writer lock sidecar next to the DB.
                && **p != Path::new(".stories.doltlite-lock")
                && !p.starts_with("games")
        })
        .collect();
    assert!(
        stray.is_empty(),
        "no side files beyond the shared DB (+ input packs): {stray:?}"
    );

    let store = Store::open(&db_path(&parent)).expect("open store");
    let t = tables(&store);
    for expected in [
        "manifest",
        "chronicle",
        "scope_kinds",
        "scope_instances",
        "lore_kinds",
        "lore_records",
        "rule_modules",
        "rule_entries",
        "cal_declarations",
    ] {
        assert!(
            t.contains(expected),
            "table {expected} lives in the shared DB"
        );
    }
}
// --- §3.7 mapping 4: History ---------------------------------------------------

/// §3.7 "History": event firing and schedule changes are chronicle events
/// (§1.5) applied under the request→validate→apply pipeline (§1.1);
/// cross-day recall uses the (day, scope, type) index over the ONE
/// chronicle and the date-indexed events table — never a second log.
#[test]
fn history_no_second_log() {
    let parent = TempParent::new("history");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    )
    .expect("create story");
    let store = &created.store;

    // Creation seeds the chronicle's opening record (§1.5 pass "create").
    assert_eq!(
        column(store, "SELECT id FROM chronicle"),
        vec!["create#0"],
        "creation seeds the opening chronicle record"
    );

    // Event firing is a stored event record (§3.5) — one mechanism, the
    // events table, not a parallel log.
    let ev = event_with(
        "event.story.history",
        "scope.region.alpha",
        Visibility::Player,
    );
    create_event(store, &ev).expect("create event");

    // Cross-day recall: the scheduled-date index answers range queries;
    // a disjoint day range comes back empty (no hidden second log).
    let hits: Vec<String> = list_events_scheduled_between(store, day(0), day(10))
        .expect("range query")
        .into_iter()
        .map(|r| r.event_id.as_str().to_string())
        .collect();
    assert_eq!(hits, vec!["event.story.history"]);
    assert!(
        list_events_scheduled_between(store, day(20), day(30))
            .expect("range query")
            .is_empty(),
        "disjoint day range is empty — recall is indexed, not logged twice"
    );

    // Schedule/pass changes append to THE chronicle (§1.5), under a
    // distinct pass id (creation already owns "create").
    for step in [0usize, 1] {
        chronicle_append(
            store,
            &ChronicleRecord {
                pass_id: "creation".to_string(),
                step_seq: step,
                day: 5,
                scope: "core".to_string(),
                rtype: "schedule".to_string(),
                payload: json!({"moved": "event.story.history"}),
                visibility: Visibility::Player,
                provenance: Provenance::Authored,
            },
        )
        .expect("append chronicle record");
    }
    assert_eq!(
        column(store, "SELECT id FROM chronicle"),
        vec!["create#0", "creation#0", "creation#1"],
        "all history lives in the one chronicle"
    );

    // The (day, scope, type) recall index exists (§1.5).
    let indexed: Vec<String> = store
        .query(
            "SELECT name FROM sqlite_master WHERE type='index' AND name='chronicle_day_scope_type'",
            &[],
        )
        .expect("index probe")
        .into_iter()
        .filter_map(|row| row.get(0).and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    assert_eq!(
        indexed,
        vec!["chronicle_day_scope_type"],
        "(day, scope, type) recall index present"
    );

    // Table census: no side table named like a second log/history
    // store (engine-internal tables excluded). "log" is matched as an
    // underscore-delimited word, NOT a bare substring — `item_catalog`
    // (T5) contains "cata-LOG" but is a definition table, not a log;
    // a genuine second log store would be named `*_log`/`log_*`-style
    // or contain `history`.
    let all_tables = tables(store);
    let suspicious: Vec<&String> = all_tables
        .iter()
        .filter(|name| {
            let lower = name.to_lowercase();
            !lower.starts_with("dolt")
                && !lower.starts_with("sqlite")
                && (lower.contains("_log") || lower.starts_with("log") || lower.contains("history"))
        })
        .collect();
    assert!(
        suspicious.is_empty(),
        "no second log/history table: {suspicious:?}"
    );
}

// --- §3.7 mapping 5: Visibility ------------------------------------------------

/// §3.7 "Visibility": hidden events and secret lore are §1.6 visibility
/// tags on PRESENT records — nothing secret by omission. The audience
/// predicate is a total order (Gm sees Player content; Player never sees
/// Gm-only content).
#[test]
fn visibility_tags_not_omission() {
    // The §1.6 audience predicate is a total order, not a filter list.
    assert!(Visibility::Player.visible_to_audience(Visibility::Gm));
    assert!(Visibility::Player.visible_to_audience(Visibility::Player));
    assert!(Visibility::Gm.visible_to_audience(Visibility::Gm));
    assert!(!Visibility::Gm.visible_to_audience(Visibility::Player));
    // Wire format round-trips (§1.6 tags are stored values, not structure).
    assert_eq!(
        Visibility::parse(Visibility::Gm.as_text()),
        Some(Visibility::Gm)
    );
    assert_eq!(
        Visibility::parse(Visibility::Player.as_text()),
        Some(Visibility::Player)
    );
    assert_eq!(Visibility::parse("nobody"), None);

    let parent = TempParent::new("visibility");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    )
    .expect("create story");
    let store = &created.store;

    // Secret lore is PRESENT and tagged, not omitted from the store.
    assert_eq!(
        column(store, "SELECT visibility FROM lore_records"),
        vec!["gm"],
        "secret lore exists, tagged gm (§1.6) — nothing by omission"
    );

    // A hidden event is likewise a present, tagged record: it stores,
    // reads back hidden, and still answers schedule queries (the recall
    // path applies no visibility filtering of its own).
    let secret = event_with("event.story.gmsecret", "scope.region.alpha", Visibility::Gm);
    create_event(store, &secret).expect("create gm event");
    let stored = get_event(store, &secret.event_id)
        .expect("get event")
        .expect("present");
    assert!(stored.hidden(), "gm-tagged event reports hidden");
    let scheduled: Vec<String> = list_events_scheduled_between(store, day(0), day(10))
        .expect("range query")
        .into_iter()
        .map(|r| r.event_id.as_str().to_string())
        .collect();
    assert!(
        scheduled.contains(&"event.story.gmsecret".to_string()),
        "hidden events still answer schedule queries: {scheduled:?}"
    );
}

// --- §3.7 mapping 6: Modules ---------------------------------------------------

/// §3.7 "Modules": calendar (§3.4) and rule modules (§3.2) are declared,
/// selected-by-ID, extensible content — the same module pattern the
/// foundations apply to prompts/profiles (§1.3 manifest selections). Two
/// packs on disk, two stories: each materializes exactly its selected
/// modules, by full id, and the selections are recorded in the manifest.
#[test]
fn modules_selected_by_id() {
    let parent = TempParent::new("modules");
    let games = parent.path().join("games");
    write_pack(&games, "alpha", "region");
    write_pack(&games, "beta", "region");
    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-alpha", "alpha"),
    )
    .expect("create story-alpha");
    let store = &created.store;
    assert_eq!(
        manifest_get(store, "selections.game").expect("get"),
        Some("alpha".to_string())
    );
    assert_eq!(
        manifest_get(store, "selections.ruleset").expect("get"),
        Some("rule.mod.alpha".to_string())
    );
    assert_eq!(
        manifest_get(store, "selections.calendar_module").expect("get"),
        Some("cal.standard.alpha".to_string())
    );
    assert_eq!(
        column(store, "SELECT module_id FROM rule_modules"),
        vec!["rule.mod.alpha"]
    );
    assert_eq!(
        column(store, "SELECT entry_id FROM rule_entries"),
        vec!["rule.check.alpha"]
    );
    assert_eq!(
        column(store, "SELECT cal_id FROM cal_declarations"),
        vec!["cal.standard.alpha"]
    );
    drop(created); // single-writer model: release before story-beta opens

    let beta = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-beta", "beta"),
    )
    .expect("create story-beta");
    let bstore = &beta.store;
    assert_eq!(
        manifest_get(bstore, "selections.ruleset").expect("get"),
        Some("rule.mod.beta".to_string())
    );
    assert_eq!(
        column(bstore, "SELECT module_id FROM rule_modules"),
        vec!["rule.mod.beta"],
        "story-beta materializes ITS selected modules, not alpha's"
    );
    assert_eq!(
        column(bstore, "SELECT entry_id FROM rule_entries"),
        vec!["rule.check.beta"]
    );
    assert_eq!(
        column(bstore, "SELECT cal_id FROM cal_declarations"),
        vec!["cal.standard.beta"]
    );
}

// --- T9-QA carry: scope dependency cycles --------------------------------------

/// T9-QA carry: mutually-parented scope instances form a dependency cycle;
/// creation fails with a NAMED error (every cycle member listed) and the
/// branch cut is cleaned up — no story branch left behind.
#[test]
fn cyclic_scope_instances_named_and_cleaned_up() {
    let parent = TempParent::new("cycle");
    let games = parent.path().join("games");
    // lore/event anchors resolve (scope.region.cyc is declared), so the
    // pack stage passes; the cycle is caught by the materializer's
    // topological sort.
    build_pack(
        &games,
        "cyc",
        "region",
        default_lore("cyc", "region"),
        json!([
            {
                "id": "scope.region.cyc",
                "kind": "region",
                "parent": "scope.region.cyc2",
                "label": "A"
            },
            {
                "id": "scope.region.cyc2",
                "kind": "region",
                "parent": "scope.region.cyc",
                "label": "B"
            }
        ]),
    );
    let err = match create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-cyc", "cyc"),
    ) {
        Err(e) => e,
        Ok(_) => panic!("cyclic instances must fail creation"),
    };
    let msg = err.to_string();
    assert!(
        msg.contains("dependency cycle"),
        "cycle is named in the error: {msg}"
    );
    // Parse the named members after "among: " (ids joined ", ", deduped
    // and sorted by the BTreeSet) and pin EXACT membership — a substring
    // count would be ambiguous here because "scope.region.cyc" prefixes
    // "scope.region.cyc2".
    let listed: Vec<&str> = msg
        .split("among: ")
        .nth(1)
        .expect("cycle error names the members")
        .split(", ")
        .collect();
    assert_eq!(
        listed,
        vec!["scope.region.cyc", "scope.region.cyc2"],
        "error names exactly the two cycle members: {msg}"
    );
    assert_no_branches(&parent);
}

// --- T9-QA carry: lore tier pass-through ---------------------------------------

/// T9-QA carry: the lore `tier` is content, not a store policy — an
/// evolving record materializes with its tier preserved alongside static
/// records (the §3.1 tiering is data the store carries, §1.7).
#[test]
fn lore_tier_passes_through_materialization() {
    let parent = TempParent::new("tier");
    let games = parent.path().join("games");
    let anchor = "scope.region.tierpack";
    build_pack(
        &games,
        "tierpack",
        "region",
        json!([
            {
                "id": "lore.root.tierpack",
                "kind": "world",
                "tier": "static",
                "scope_anchor": anchor,
                "visibility": "gm",
                "body": {},
                "label": "Static lore"
            },
            {
                "id": "lore.evolving.tierpack",
                "kind": "world",
                "tier": "evolving",
                "scope_anchor": anchor,
                "visibility": "player",
                "body": {},
                "label": "Evolving lore"
            }
        ]),
        default_instances("tierpack", "region"),
    );
    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-tier", "tierpack"),
    )
    .expect("create story");
    let store = &created.store;
    assert_eq!(
        column(store, "SELECT tier FROM lore_records"),
        vec!["evolving", "static"],
        "tier survives materialization for every record"
    );
}
