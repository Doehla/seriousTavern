//! T6 integration suite: campaign materialization, manifest, and the
//! creation pass (validate → materialize → apply + opening checkpoint),
//! per docs/tasks/t6-design.md's test matrix.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::campaign::{
    CampaignError, CreationInput, Selections, create_campaign, manifest_get, sha256_hex,
    write_asset,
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

/// The repo fixture baseline (OQ-1).
fn baseline_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/baseline/baseline.json")
}

fn make_input(campaign_id: &str) -> CreationInput {
    CreationInput {
        campaign_id: campaign_id.to_string(),
        name: "Test Campaign".to_string(),
        baseline_path: baseline_path(),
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

/// Test matrix 1: create-from-fixture yields folder layout, manifest rows,
/// and the opening event (create#0).
#[test]
fn create_from_fixture_yields_folder_manifest_opening_event() {
    let parent = TempParent::new("create");
    let created = create_campaign(&make_input("camp_ok"), parent.path()).expect("create");

    // Folder layout (OQ-4).
    assert!(created.folder.root.is_dir());
    assert!(created.folder.store_path.is_file());
    assert!(created.folder.assets.is_dir());
    assert!(created.folder.journal.is_dir());
    assert!(created.folder.baseline.is_dir());

    // Baseline copied byte-identically into the campaign folder (§1.3).
    let copied = created.folder.baseline.join("baseline.json");
    assert_eq!(
        fs::read(&copied).expect("read copy"),
        fs::read(baseline_path()).expect("read fixture")
    );

    // Manifest rows (OQ-2).
    let store = &created.store;
    assert_eq!(
        manifest_get(store, "campaign.id").expect("q").as_deref(),
        Some("camp_ok")
    );
    assert_eq!(
        manifest_get(store, "campaign.name").expect("q").as_deref(),
        Some("Test Campaign")
    );
    assert!(
        manifest_get(store, "baseline.version")
            .expect("q")
            .is_some()
    );
    assert!(
        manifest_get(store, "baseline.content_hash")
            .expect("q")
            .is_some()
    );
    assert_eq!(
        manifest_get(store, "selections.ruleset")
            .expect("q")
            .as_deref(),
        Some("basic")
    );
    assert_eq!(
        manifest_get(store, "selections.prompt_config")
            .expect("q")
            .as_deref(),
        Some("default")
    );
    assert_eq!(
        manifest_get(store, "selections.calendar_module")
            .expect("q")
            .as_deref(),
        Some("embedded")
    );
    assert_eq!(
        manifest_get(store, "selections.scene_tracker")
            .expect("q")
            .as_deref(),
        Some("embedded")
    );

    // ref_index: one ref → the opening commit hash.
    let ref_index: serde_json::Value =
        serde_json::from_str(&manifest_get(store, "ref_index").expect("q").expect("row"))
            .expect("json");
    let obj = ref_index.as_object().expect("object");
    assert_eq!(obj.len(), 1);
    assert_eq!(
        obj.values().next().expect("hash").as_str(),
        Some(created.checkpoint.commit_hash.as_str())
    );

    // Opening event (create#0).
    let recs = all_records(store);
    assert_eq!(recs.len(), 1, "exactly the opening record");
    let r = &recs[0];
    assert_eq!(r.pass_id, "create");
    assert_eq!(r.step_seq, 0);
    assert_eq!(r.day, 0);
    assert_eq!(r.scope, "core");
    assert_eq!(r.rtype, "opening");
    assert_eq!(r.visibility, Visibility::Player);
    assert_eq!(r.provenance, Provenance::Authored);
    assert_eq!(r.payload["start_message"], serde_json::json!("It begins."));
    assert_eq!(r.payload["campaign_id"], serde_json::json!("camp_ok"));
}

/// Test matrix 2: two campaigns from the same baseline → identical baseline
/// copies, equal entity id sets, equal store content hashes after the
/// opening checkpoint (deterministic replay identity, §4).
#[test]
fn two_campaigns_same_baseline_identical_entity_ids() {
    let p1 = TempParent::new("same1");
    let p2 = TempParent::new("same2");
    let c1 = create_campaign(&make_input("camp_same"), p1.path()).expect("create 1");
    let c2 = create_campaign(&make_input("camp_same"), p2.path()).expect("create 2");

    // Byte-identical baseline copies.
    let b1 = fs::read(c1.folder.baseline.join("baseline.json")).expect("b1");
    let b2 = fs::read(c2.folder.baseline.join("baseline.json")).expect("b2");
    assert_eq!(b1, b2);

    // Entity id sets equal (sorted id vectors from each copied file).
    fn entity_ids(path: std::path::PathBuf) -> Vec<String> {
        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json");
        let mut ids: Vec<String> = v["entities"]
            .as_array()
            .expect("array")
            .iter()
            .map(|e| e["id"].as_str().expect("id").to_string())
            .collect();
        ids.sort();
        ids
    }
    assert!(!entity_ids(c1.folder.baseline.join("baseline.json")).is_empty());
    assert_eq!(
        entity_ids(c1.folder.baseline.join("baseline.json")),
        entity_ids(c2.folder.baseline.join("baseline.json"))
    );

    // Replay identity: content hashes of the opening checkpoints match
    // (commit hashes are opaque pointers, §4 — not compared).
    assert_eq!(c1.checkpoint.content_hashes, c2.checkpoint.content_hashes);
}

/// Test matrix 3: invalid inputs are rejected BEFORE any folder is created
/// (OQ-5 stage 1: parent dir unchanged).
#[test]
fn invalid_input_rejected_pre_materialization() {
    let parent = TempParent::new("invalid");

    // Bad campaign id (grammar).
    let mut bad = make_input("Bad Id");
    assert!(create_campaign(&bad, parent.path()).is_err());
    assert!(parent.path().read_dir().expect("read").next().is_none());

    // Unknown/invalid selection value.
    bad = make_input("camp_bad");
    bad.selections.ruleset = "Not A Segment!".to_string();
    assert!(create_campaign(&bad, parent.path()).is_err());
    assert!(parent.path().read_dir().expect("read").next().is_none());

    // Empty start message.
    bad = make_input("camp_bad");
    bad.start_message = "   ".to_string();
    assert!(create_campaign(&bad, parent.path()).is_err());
    assert!(parent.path().read_dir().expect("read").next().is_none());

    // Baseline path that does not exist.
    bad = make_input("camp_bad");
    bad.baseline_path = parent.path().join("missing.json");
    assert!(create_campaign(&bad, parent.path()).is_err());
    assert!(parent.path().read_dir().expect("read").next().is_none());
}

/// Test matrix 4: the opening event is the FIRST record in recall order,
/// even after later records exist; payload carries the start message.
#[test]
fn opening_event_is_first_chronicle_record() {
    let parent = TempParent::new("order");
    let created = create_campaign(&make_input("camp_order"), parent.path()).expect("create");

    // Append a later record (day 1) directly via SQL so recall order has
    // something to sort against; create#0 must still come first.
    created.store.query(
        "INSERT INTO chronicle (id, pass_id, step_seq, day, scope, type, payload, visibility, provenance) \
         VALUES ('zzz#0', 'zzz', 0, 1, 'core', 'later', '{}', 'player', 'authored')",
        &[],
    ).expect("insert later record");

    let recs = all_records(&created.store);
    assert!(recs.len() >= 2);
    let first = &recs[0];
    assert_eq!(first.pass_id, "create");
    assert_eq!(first.step_seq, 0);
    assert_eq!(first.rtype, "opening");
    assert_eq!(
        first.payload["start_message"],
        serde_json::json!("It begins.")
    );
    assert_eq!(first.visibility, Visibility::Player);
    assert_eq!(first.provenance, Provenance::Authored);
}

/// Test matrix 5: apply-stage failure leaves no partial state — a
/// pre-existing conflicting chronicle row (PK `create#0`) makes the
/// apply-stage INSERT fail; the driver must clean the folder entirely
/// (mirrors T4's failed-pass zero-row guarantee).
#[test]
fn failed_creation_leaves_no_partial_state() {
    let parent = TempParent::new("fail");
    let root = parent.path().join("camp_fail");

    // Pre-materialize: folder + store with a conflicting chronicle row.
    fs::create_dir_all(&root).expect("mkdir root");
    {
        let store = Store::create(&root.join("camp_fail.doltlite")).expect("pre-store");
        store
            .query(
                "INSERT INTO chronicle (id, pass_id, step_seq, day, scope, type, payload, visibility, provenance) \
                 VALUES ('create#0', 'create', 0, 0, 'core', 'opening', '{}', 'player', 'authored')",
                &[],
            )
            .expect("conflicting row");
    } // store dropped; file stays

    let result = create_campaign(&make_input("camp_fail"), parent.path());
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("apply stage must fail on PK conflict"),
    };
    // The apply-stage INSERT hits the PK conflict → effect failure (the
    // executor's error variant), not a stage failure.
    assert!(
        matches!(err, CampaignError::Flow(FlowError::Effect { .. })),
        "apply-stage effect failure expected, got: {err}"
    );

    // Full cleanup: folder root gone, store file gone (removable). This
    // subsumes the design's raw COUNT 0 check — the store file is deleted
    // with the folder, so there is no chronicle left to count.
    assert!(!root.exists(), "folder cleaned up");
    assert!(!root.join("camp_fail.doltlite").exists(), "store file gone");
}

/// Assets are content-addressed (OQ-3): the file name is the sha256 hex
/// of the bytes; rewriting the same content is idempotent.
#[test]
fn assets_are_content_addressed() {
    let parent = TempParent::new("asset");
    let created = create_campaign(&make_input("camp_asset"), parent.path()).expect("create");

    let bytes = b"hello tavern".to_vec();
    let name = write_asset(&created.folder, "png", &bytes).expect("write asset");
    assert_eq!(name, format!("{}.png", sha256_hex(&bytes)));
    assert_eq!(
        fs::read(created.folder.assets.join(&name)).expect("read"),
        bytes
    );

    // Same content → same name, no duplicate file.
    let again = write_asset(&created.folder, ".png", &bytes).expect("rewrite");
    assert_eq!(again, name);
    assert_eq!(
        fs::read_dir(&created.folder.assets).expect("read").count(),
        1
    );

    // Path-traversal / empty extensions are rejected before any write.
    assert!(write_asset(&created.folder, "a/../../x", b"z").is_err());
    assert!(write_asset(&created.folder, "..", b"z").is_err());
    assert!(write_asset(&created.folder, "", b"z").is_err());
    assert_eq!(
        fs::read_dir(&created.folder.assets).expect("read").count(),
        1
    );
}
