//! 0003-T4 integration suite: story creation on the shared store
//! (branch → validate → apply), per-story manifest rows, story-scoped
//! checkpoint refs, and failed-creation cleanup.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::campaign::{
    CampaignError, CreationInput, Selections, create_story, manifest_get, write_content_file,
};
use serious_tavern::chronicle::{self, Provenance, RecordFilter, Visibility};
use serious_tavern::flow::FlowError;
use serious_tavern::store::Store;

fn empty_filter() -> RecordFilter {
    RecordFilter {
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

fn make_input(story_id: &str) -> CreationInput {
    CreationInput {
        story_id: story_id.to_string(),
        name: "Test Story".to_string(),
        selections: Selections {
            ruleset: "basic".to_string(),
            prompt_config: "default".to_string(),
            calendar_module: "embedded".to_string(),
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
    let created =
        create_story(parent.path(), &fixture_dir(), &make_input("quest-a")).expect("create story");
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
        ("ruleset", "basic"),
        ("prompt_config", "default"),
        ("calendar_module", "embedded"),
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
    let a = create_story(parent.path(), &fixture_dir(), &make_input("story-a")).expect("a");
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
    let b = create_story(parent.path(), &fixture_dir(), &make_input("story-b")).expect("b");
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
    create_story(parent.path(), &fixture_dir(), &make_input("quest-a")).expect("first");
    let err = match create_story(parent.path(), &fixture_dir(), &make_input("quest-a")) {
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
/// branches (story enumeration = branch list). Includes the post-branch
/// cleanup path: a valid id with an invalid selection value passes the
/// branch stage, fails validate, and the branch is cleaned up (design doc
/// OQ-T4-2: apply-stage failure without hooks folds in here).
#[test]
fn invalid_input_rejected_no_branch() {
    let parent = TempParent::new("invalid-input");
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
        let err = match create_story(parent.path(), &fixture_dir(), &input) {
            Ok(_) => panic!("{label}: creation must fail"),
            Err(e) => e,
        };
        // Named failure (§9): a stage failure carrying the underlying
        // message. id-level cases must fail at the branch-stage pre-check;
        // the three post-branch cases must fail specifically at validate
        // (their branch was cut first — that is what exercises cleanup).
        let expected_step = if matches!(
            label,
            "empty name" | "empty start message" | "invalid selection value"
        ) {
            "validate"
        } else {
            "branch"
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
    let created =
        create_story(parent.path(), &fixture_dir(), &make_input("quest-a")).expect("create");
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
