//! 0003-T4 integration suite: story creation on the shared store
//! (pack → branch → validate → apply), per-story manifest rows,
//! story-scoped checkpoint refs, and failed-creation cleanup. T9 adds the
//! fixture game pack every creation selects (see `fixture_games`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::campaign::{
    CampaignError, CreationInput, Selections, create_story, manifest_get, write_content_file,
};
use serious_tavern::chronicle::{self, Provenance, RecordFilter, Visibility};
use serious_tavern::flow::FlowError;
use serious_tavern::llm::Role;
use serious_tavern::prompt_config::resolve;
use serious_tavern::store::Store;

fn empty_filter() -> RecordFilter {
    RecordFilter {
        day_range: None,
        day: None,
        scope: None,
        rtype: None,
        visibility: None,
    }
}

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
            std::env::temp_dir().join(format!("st-camp-{}-{}-{}", std::process::id(), label, n));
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

// --- T9 fixture game pack -------------------------------------------------------

/// Minimal calendar declaration (week_length 1, one 10-day month — the
/// smallest structure passing §3.4 validation), from the game_pack.rs
/// fixture set.
const CAL_JSON: &str = r#"{
  "calendars": [
    {
      "cal_id": "cal.standard.testcal",
      "structure": {
        "name": "Test Cal",
        "epochs": [{"name": "Dawn Age", "start_day": 0}],
        "week_length": 1,
        "week_names": ["day"],
        "months": [{"name": "m1", "length": 10}],
        "day_label": "day",
        "festivals": []
      }
    }
  ]
}"#;

/// One lore record anchored at the pack's scope instance.
const LORE_JSON: &str = r#"{
  "lore": [
    {
      "id": "lore.root.testgame",
      "kind": "world",
      "tier": "static",
      "scope_anchor": "scope.region.hq",
      "visibility": "gm",
      "body": {},
      "label": "Test lore"
    }
  ]
}"#;

/// One module + one entry. Entry ids follow the `rule.<check|tracker|
/// procedure>.*` grammar the materialization gate derives kinds from
/// (T8's `rule.entry.first` loads but would be refused at apply time).
const RULES_JSON: &str = r#"{
  "modules": [{"module_id": "rule.mod.core", "label": "Core", "body": {}}],
  "entries": [
    {
      "entry_id": "rule.check.first",
      "module_id": "rule.mod.core",
      "kind": "check",
      "refs": [],
      "body": {}
    }
  ]
}"#;

/// One event (event templates are NOT materialized at creation — T9 scope
/// note — but the file must exist for the manifest inventory).
const EVENTS_JSON: &str = r#"{
  "events": [
    {
      "event_id": "event.story.intro",
      "scope_anchor": "scope.region.hq",
      "scheduled_day": 5,
      "window_start": null,
      "window_end": null,
      "player_agreed": false,
      "undecided": false,
      "world_event": false,
      "visibility": "player",
      "prereqs": [],
      "resource_reqs": []
    }
  ]
}"#;

/// One scope kind + one instance (the lore/event anchor target).
const SCOPE_JSON: &str = r#"{
  "kinds": [{"kind": "region", "parent_kind": null, "label": "Region"}],
  "instances": [
    {"id": "scope.region.hq", "kind": "region", "parent": null, "label": "HQ"}
  ]
}"#;

/// Baseline characters/orgs/items (T7): refs resolve within the pack
/// (char.npc.guide, item.catalog.potion, scope.region.hq) so the
/// dangling report stays empty.
const CHARACTERS_JSON: &str = r#"{
  "characters": [
    {"id": "char.npc.guide", "label": "Test guide", "kind": "npc", "body": {}}
  ]
}"#;

const ORGS_JSON: &str = r#"{
  "orgs": [
    {
      "id": "org.faction.testguild",
      "label": "Test Guild",
      "kind": "faction",
      "body": {},
      "members": ["char.npc.guide"],
      "cohesion_level": "cohesive",
      "stock": [{"item_ref": "item.catalog.potion", "qty": 3}],
      "scope_anchor": "scope.region.hq"
    }
  ]
}"#;

const ITEMS_JSON: &str = r#"{
  "items": [
    {
      "catalog_id": "item.catalog.potion",
      "name": "Potion",
      "description": "",
      "category": "consumable",
      "resclass_ref": null,
      "properties": {}
    }
  ]
}"#;

/// Write a minimal VALID game pack under `<parent>/games/<slug>` (hand-
/// rolled — no tempfile dep; the pack lives under the temp parent so
/// TempParent's Drop removes everything) and return the games dir.
fn fixture_games(parent: &TempParent, slug: &str) -> PathBuf {
    let dir = parent.path().join("games").join(slug);
    fs::create_dir_all(&dir).expect("create games dir");
    for (name, contents) in [
        ("calendar.json", CAL_JSON),
        ("lore.json", LORE_JSON),
        ("rules.json", RULES_JSON),
        ("events.json", EVENTS_JSON),
        ("scope.json", SCOPE_JSON),
        ("characters.json", CHARACTERS_JSON),
        ("orgs.json", ORGS_JSON),
        ("items.json", ITEMS_JSON),
    ] {
        fs::write(dir.join(name), contents).expect("write pack file");
    }
    let inventory: Vec<String> = [
        "calendar.json",
        "lore.json",
        "rules.json",
        "events.json",
        "scope.json",
        "characters.json",
        "orgs.json",
        "items.json",
    ]
    .iter()
    .map(|f| format!("\"{f}\""))
    .collect();
    fs::write(
        dir.join("game.json"),
        format!(
            "{{\"slug\": \"{slug}\", \"version\": 1, \"content\": [{}]}}",
            inventory.join(", ")
        ),
    )
    .expect("write pack manifest");
    parent.path().join("games")
}

fn make_input(story_id: &str) -> CreationInput {
    CreationInput {
        story_id: story_id.to_string(),
        name: "Test Story".to_string(),
        // T9 (D2/D3): `ruleset`/`calendar_module` carry FULL ids matching
        // the fixture pack; word segments ("basic"/"embedded") are invalid.
        selections: Selections {
            game: "testgame".to_string(),
            ruleset: "rule.mod.core".to_string(),
            prompt_config: "default".to_string(),
            calendar_module: "cal.standard.testcal".to_string(),
            scene_tracker: "embedded".to_string(),
        },
        start_message: "It begins.".to_string(),
    }
}

fn all_records(store: &Store) -> Vec<chronicle::ChronicleRecord> {
    chronicle::query(store, &empty_filter(), None).expect("query chronicle")
}

/// Main head hash via the store's own query escape hatch.
fn main_head(store: &Store) -> String {
    let rows = store
        .query("SELECT hash FROM dolt_branches() WHERE name = 'main'", &[])
        .expect("query main head");
    rows.first()
        .and_then(|r| r.get(0))
        .and_then(|v| v.as_str())
        .expect("main head row")
        .to_string()
}

/// Story-branch names currently in the store.
fn story_names(store: &Store) -> Vec<String> {
    store
        .list_story_branches()
        .expect("list branches")
        .into_iter()
        .map(|b| b.name)
        .collect()
}
/// Test 1: end-to-end creation — story branch with per-story manifest rows,
/// opening chronicle record, story-scoped checkpoint ref; main stays clean.
#[test]
fn create_story_end_to_end() {
    let parent = TempParent::new("end-to-end");
    let games = fixture_games(&parent, "testgame");
    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("quest-a"),
    )
    .expect("create story");
    assert_eq!(created.story_id, "quest-a");
    assert!(!created.branch_point.is_empty());
    // The returned store sits on the story branch with its rows.
    let store = &created.store;
    assert_eq!(
        manifest_get(store, "story.id").expect("get").as_deref(),
        Some("quest-a")
    );
    assert_eq!(
        manifest_get(store, "story.name").expect("get").as_deref(),
        Some("Test Story")
    );
    // ALL selection rows are recoverable from the story branch (§1.3).
    for (field, value) in [
        ("game", "testgame"),
        ("ruleset", "rule.mod.core"),
        ("prompt_config", "default"),
        ("calendar_module", "cal.standard.testcal"),
        ("scene_tracker", "embedded"),
    ] {
        assert_eq!(
            manifest_get(store, &format!("selections.{field}"))
                .expect("get")
                .as_deref(),
            Some(value),
            "selection {field}"
        );
    }
    assert_eq!(
        manifest_get(store, "story.branch_point")
            .expect("get")
            .as_deref(),
        Some(created.branch_point.as_str())
    );
    // Baseline provenance rows are inherited from main, not rewritten.
    assert!(
        manifest_get(store, "baseline.version")
            .expect("get")
            .is_some()
    );
    assert!(
        manifest_get(store, "baseline.content_hash")
            .expect("get")
            .is_some()
    );
    // ref_index maps the story-scoped checkpoint ref → its commit.
    let ref_index = manifest_get(store, "ref_index")
        .expect("get")
        .expect("ref_index row");
    let parsed: serde_json::Value = serde_json::from_str(&ref_index).expect("ref_index json");
    let ref_name = created.checkpoint.ref_name.as_str().to_string();
    assert!(
        ref_name.contains("quest-a-create"),
        "ref scoped: {ref_name}"
    );
    assert_eq!(
        parsed[ref_name.as_str()].as_str(),
        Some(created.checkpoint.commit_hash.as_str())
    );
    // Main carries NO story rows and its head is unchanged. Single-writer
    // discipline (§1.3): release the story connection before opening a
    // second one for the main checks (cf. test 2).
    let branch_point = created.branch_point.clone();
    drop(created);
    let main_store = Store::open(&parent.path().join("stories.doltlite")).expect("open main");
    main_store.checkout("main").expect("checkout main");
    assert!(
        manifest_get(&main_store, "story.id")
            .expect("get")
            .is_none()
    );
    assert_eq!(main_head(&main_store), branch_point);
}

/// Test 2: two stories on one shared DB are independent — a marker committed
/// on story-a is invisible to story-b and to main, and returns on story-a.
#[test]
fn two_stories_independent() {
    let parent = TempParent::new("two-stories");
    let games = fixture_games(&parent, "testgame");
    let a = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-a"),
    )
    .expect("a");
    // Commit a marker row on story-a, then move to main.
    a.store
        .query(
            "INSERT INTO manifest (key, value) VALUES ('marker', 'from-a')",
            &[],
        )
        .expect("insert marker");
    a.store.commit("marker on story-a").expect("commit marker");
    a.store.checkout("main").expect("checkout main");
    // Single-writer model (§1.3): release story-a's connection before
    // story-b opens the shared DB for writing.
    drop(a);
    let b = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("story-b"),
    )
    .expect("b");
    // story-b sees no marker (it was committed on story-a only).
    assert!(manifest_get(&b.store, "marker").expect("get").is_none());
    // Back on story-a the marker is visible again; both stories coexist.
    b.store.checkout("story-a").expect("checkout story-a");
    assert_eq!(
        manifest_get(&b.store, "marker").expect("get").as_deref(),
        Some("from-a")
    );
    assert_eq!(
        story_names(&b.store),
        vec!["story-a".to_string(), "story-b".to_string()]
    );
    // main is untouched by either story: head equals the branch point story-b
    // was cut from, and carries no story rows (§1.3: main never moves).
    let main_head_at_b = b.branch_point.clone();
    drop(b);
    let main_store = Store::open(&parent.path().join("stories.doltlite")).expect("open main");
    main_store.checkout("main").expect("checkout main");
    assert_eq!(main_head(&main_store), main_head_at_b);
    assert!(
        manifest_get(&main_store, "story.id")
            .expect("get")
            .is_none()
    );
}

/// Test 3: a duplicate story id is rejected with a named error; the branch
/// list is unchanged and the store stays usable (no corruption).
#[test]
fn duplicate_story_id_rejected() {
    let parent = TempParent::new("duplicate");
    let games = fixture_games(&parent, "testgame");
    create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("quest-a"),
    )
    .expect("first");
    let err = match create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("quest-a"),
    ) {
        Ok(_) => panic!("duplicate must fail"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(msg.contains("already exists"), "named error: {msg}");
    let store = Store::open(&parent.path().join("stories.doltlite")).expect("open");
    assert_eq!(story_names(&store), vec!["quest-a".to_string()]);
    // The store stays usable after the refusal: the existing story branch
    // checks out and its rows read back (no corruption).
    store.checkout("quest-a").expect("checkout existing story");
    assert_eq!(
        manifest_get(&store, "story.id").expect("get").as_deref(),
        Some("quest-a")
    );
}

/// Test 4: invalid input is rejected with named errors and leaves NO phantom
/// branches (story enumeration = branch list). Covers both cleanup paths:
/// id-level cases fail at the branch pre-check (nothing to clean up), while
/// an invalid selection now fails at the PACK stage — before the branch is
/// cut (T9 D3). The empty name/message cases still pass pack + branch and
/// fail validate, exercising the post-branch cleanup (design doc OQ-T4-2:
/// apply-stage failure without hooks folds in here).
#[test]
fn invalid_input_rejected_no_branch() {
    let parent = TempParent::new("invalid-input");
    let games = fixture_games(&parent, "testgame");
    let cases: Vec<(CreationInput, &str)> = vec![
        (make_input("Quest"), "uppercase id"),
        (make_input("main"), "reserved id"),
        (make_input(""), "empty id"),
        (
            CreationInput {
                name: String::new(),
                ..make_input("story-x")
            },
            "empty name",
        ),
        (
            CreationInput {
                start_message: String::new(),
                ..make_input("story-x")
            },
            "empty start message",
        ),
        (
            CreationInput {
                selections: Selections {
                    ruleset: "BAD".to_string(),
                    ..make_input("story-x").selections
                },
                ..make_input("story-x")
            },
            "invalid selection value",
        ),
    ];
    for (input, label) in cases {
        let err = match create_story(parent.path(), &fixture_dir(), &games, &input) {
            Ok(_) => panic!("{label}: creation must fail"),
            Err(e) => e,
        };
        // Named failure (§9): a stage failure carrying the underlying
        // message. id-level cases must fail at the branch-stage pre-check;
        // the invalid selection fails at the PACK stage (T9 D3: pack content
        // is checked BEFORE the branch is cut); the empty name/message cases
        // must fail specifically at validate (their branch was cut first —
        // that is what exercises cleanup).
        let expected_step = match label {
            "invalid selection value" => "pack",
            "empty name" | "empty start message" => "validate",
            _ => "branch",
        };
        assert!(
            matches!(
                &err,
                CampaignError::Flow(FlowError::StageFailed { step, .. }) if *step == expected_step
            ),
            "{label}: expected StageFailed(step={expected_step}), got {err}"
        );
    }
    let store = Store::open(&parent.path().join("stories.doltlite")).expect("open");
    assert!(story_names(&store).is_empty(), "no phantom branches");
}

/// Test 5: on a fresh story branch, the chronicle's first (and only) record
/// is the opening event: create#0, player-facing, authored, day 0.
#[test]
fn opening_event_is_first_record() {
    let parent = TempParent::new("opening-event");
    let games = fixture_games(&parent, "testgame");
    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("quest-a"),
    )
    .expect("create");
    let records = all_records(&created.store);
    assert_eq!(records.len(), 1, "exactly one record: {records:?}");
    let r = &records[0];
    assert_eq!(r.pass_id, "create");
    assert_eq!(r.step_seq, 0);
    assert_eq!(r.day, 0);
    assert_eq!(r.scope, "core");
    assert_eq!(r.rtype, "opening");
    assert!(matches!(r.visibility, Visibility::Player));
    assert!(matches!(r.provenance, Provenance::Authored));
    assert_eq!(r.payload["start_message"].as_str(), Some("It begins."));
    assert_eq!(r.payload["story_id"].as_str(), Some("quest-a"));
    assert_eq!(r.payload["baseline_version"].as_u64(), Some(1));
}

/// Test 6: shared assets are content-addressed — identical bytes land as one
/// file (OQ-3 invariant, now on the shared roots).
#[test]
fn assets_are_content_addressed() {
    let parent = TempParent::new("content-addressed");
    let roots = serious_tavern::campaign::ensure_shared_roots(parent.path()).expect("roots");
    let bytes = b"deterministic asset bytes".to_vec();
    let h1 = write_content_file(&roots.assets, "png", &bytes).expect("write 1");
    let h2 = write_content_file(&roots.assets, "png", &bytes).expect("write 2");
    assert_eq!(h1, h2, "same bytes → same content hash");
    let files = fs::read_dir(&roots.assets).expect("read assets").count();
    assert_eq!(files, 1, "identical bytes → one file");
}

/// 0009-T2 (§6.2): creation materializes the built-in prompt-config
/// defaults — one row per role under the selected `prompt_config` word
/// segment, and resolve serves them on the story branch.
#[test]
fn create_story_materializes_prompt_config_defaults() {
    let parent = TempParent::new("prompt-config");
    let games = fixture_games(&parent, "testgame");
    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input("quest-prompt"),
    )
    .expect("create story");
    let store = &created.store;
    let rows = store
        .query(
            "SELECT role FROM prompt_configs WHERE config_name = 'default'",
            &[],
        )
        .expect("query prompt_configs");
    assert_eq!(rows.len(), Role::ALL.len(), "one row per role");
    for role in Role::ALL {
        let tpl = resolve(store, "default", role).expect("resolve default");
        assert_eq!(tpl.role, role);
        assert_eq!(tpl.config_name, "default");
        assert!(!tpl.blocks.is_empty(), "default blocks exist");
    }
}
