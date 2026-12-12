//! 0003-T3 integration suite: shared-store bootstrap — one shared DB with
//! the baseline committed to `main`, shared content-hash-keyed roots, and
//! story writes that never alter `main`'s tree (§1.3).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::campaign::{
    self, CampaignError, ensure_shared_roots, sha256_hex, write_shared_asset, write_shared_journal,
};
use serious_tavern::chronicle::{ChronicleRecord, Provenance, Visibility};
use serious_tavern::store::Store;

/// Test-scoped temp dir: unique per test (pid + counter + label), removed on
/// drop. Hand-rolled — no tempfile dep (minimal-deps rule).
struct TempParent {
    path: PathBuf,
}

impl TempParent {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("st-boot-{}-{}-{}", std::process::id(), label, n));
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

/// The repo fixture baseline folder: `baseline.json` lives inside it.
fn fixture_baseline_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/baseline")
}

/// A minimal valid baseline folder with the given version (entities empty).
fn write_baseline_dir(parent: &Path, label: &str, version: u32) -> PathBuf {
    let dir = parent.join(label);
    fs::create_dir_all(&dir).expect("create baseline dir");
    let json = format!(
        r#"{{"version": {version}, "entities": [], "opening": {{"message": "hello"}}, "default_selections": {{"ruleset": "r", "prompt_config": "p", "calendar_module": "c", "scene_tracker": "s"}}}}"#
    );
    fs::write(dir.join("baseline.json"), json).expect("write baseline.json");
    dir
}

/// COUNT(*) on the currently checked-out branch, via the store connection.
fn count_rows(store: &Store, table: &str) -> i64 {
    store
        .query(&format!("SELECT COUNT(*) FROM {table}"), &[])
        .expect("count query")
        .first()
        .and_then(|r| r.get(0).and_then(|v| v.as_i64()))
        .expect("integer count")
}

#[test]
fn bootstrap_first_run_creates_db_and_commits_baseline_to_main() {
    let tmp = TempParent::new("first-run");
    let roots = ensure_shared_roots(tmp.path()).expect("shared roots");
    assert!(roots.assets.is_dir() && roots.journal.is_dir());

    let info = campaign::bootstrap(tmp.path(), &fixture_baseline_dir()).expect("bootstrap");
    assert_eq!(info.db_path, roots.db_path);
    assert_eq!(info.baseline_version, 1);

    let store = Store::open(&roots.db_path).expect("open bootstrapped store");
    // Baseline content + provenance are readable on main.
    assert_eq!(count_rows(&store, "baseline"), 1);
    let version = campaign::manifest_get(&store, "baseline.version")
        .expect("manifest get")
        .expect("baseline.version present");
    assert_eq!(version, "1");
    assert_eq!(
        campaign::manifest_get(&store, "baseline.content_hash")
            .expect("manifest get")
            .expect("content hash present"),
        info.baseline_content_hash
    );
    // Returned commit is main's head; working set is clean afterwards.
    let head = store
        .query("SELECT hash FROM dolt_branches() WHERE name = 'main'", &[])
        .expect("branches query")
        .first()
        .and_then(|r| r.get(0).and_then(|v| v.as_str().map(str::to_string)))
        .expect("main head");
    assert_eq!(head, info.commit_hash);
    assert!(
        store
            .query("SELECT * FROM dolt_status()", &[])
            .expect("status query")
            .is_empty(),
        "working set must be clean after bootstrap commit"
    );
}

#[test]
fn bootstrap_is_idempotent_same_commit() {
    let tmp = TempParent::new("idempotent");
    let dir = write_baseline_dir(tmp.path(), "baseline", 1);
    let first = campaign::bootstrap(tmp.path(), &dir).expect("first bootstrap");
    let second = campaign::bootstrap(tmp.path(), &dir).expect("second bootstrap");
    assert_eq!(first.commit_hash, second.commit_hash);
    assert_eq!(first.baseline_content_hash, second.baseline_content_hash);
}

#[test]
fn bootstrap_mismatched_baseline_is_rejected() {
    let tmp = TempParent::new("mismatch");
    let dir = write_baseline_dir(tmp.path(), "baseline", 1);
    let first = campaign::bootstrap(tmp.path(), &dir).expect("first bootstrap");

    // Mutate the folder's baseline: version bump must be rejected (no update
    // mechanism yet — registration is a follow-up ticket).
    let path = dir.join("baseline.json");
    let text = fs::read_to_string(&path).expect("read baseline");
    fs::write(&path, text.replace("\"version\": 1", "\"version\": 2")).expect("mutate");

    let err = campaign::bootstrap(tmp.path(), &dir).expect_err("mismatch must fail");
    assert!(
        matches!(err, CampaignError::Invalid(_)),
        "expected Invalid, got {err:?}"
    );

    // main is untouched: still the first bootstrap's commit, baseline intact.
    let store = Store::open(&first.db_path).expect("reopen");
    let head = store
        .query("SELECT hash FROM dolt_branches() WHERE name = 'main'", &[])
        .expect("branches query")
        .first()
        .and_then(|r| r.get(0).and_then(|v| v.as_str().map(str::to_string)))
        .expect("main head");
    assert_eq!(head, first.commit_hash);
    assert_eq!(count_rows(&store, "baseline"), 1);
}

#[test]
fn bootstrap_recovers_from_crashed_create_leftover() {
    let tmp = TempParent::new("leftover");
    let dir = write_baseline_dir(tmp.path(), "baseline", 1);
    let roots = ensure_shared_roots(tmp.path()).expect("roots");
    // Simulate a crash between Store::create and the baseline commit: a
    // non-empty DB file with schema but no committed baseline rows.
    let leftover = Store::create(&roots.db_path).expect("create leftover");
    drop(leftover);

    let info = campaign::bootstrap(tmp.path(), &dir).expect("bootstrap recovers");
    let store = Store::open(&info.db_path).expect("open recovered store");
    assert_eq!(count_rows(&store, "baseline"), 1);
    assert!(
        campaign::manifest_get(&store, "baseline.version")
            .expect("manifest get")
            .is_some()
    );
}

#[test]
fn baseline_assets_ingest_and_dedupe_by_content_hash() {
    let tmp = TempParent::new("assets");
    let roots = ensure_shared_roots(tmp.path()).expect("shared roots");

    // Two baseline folders sharing one asset file byte-for-byte.
    let dir_a = write_baseline_dir(tmp.path(), "a", 1);
    let dir_b = write_baseline_dir(tmp.path(), "b", 1);
    for dir in [&dir_a, &dir_b] {
        let assets = dir.join("assets");
        fs::create_dir_all(&assets).expect("asset dir");
        fs::write(assets.join("portrait.png"), b"same-bytes").expect("write asset");
    }
    // A third folder with different bytes for the same name.
    let dir_c = write_baseline_dir(tmp.path(), "c", 1);
    let assets_c = dir_c.join("assets");
    fs::create_dir_all(&assets_c).expect("asset dir");
    fs::write(assets_c.join("portrait.png"), b"different-bytes").expect("write asset");

    campaign::bootstrap(tmp.path(), &dir_a).expect("bootstrap a");
    campaign::bootstrap(tmp.path(), &dir_b).expect("bootstrap b");
    campaign::bootstrap(tmp.path(), &dir_c).expect("bootstrap c");

    // Identical bytes dedupe to one file; different bytes get their own file.
    let expected_a = format!("{}.png", sha256_hex(b"same-bytes"));
    let expected_c = format!("{}.png", sha256_hex(b"different-bytes"));
    assert!(roots.assets.join(&expected_a).is_file());
    assert!(roots.assets.join(&expected_c).is_file());
    let names: Vec<String> = fs::read_dir(&roots.assets)
        .expect("read assets")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "dedupe failed: {names:?}");
}

#[test]
fn story_writes_leave_main_untouched() {
    let tmp = TempParent::new("story-isolation");
    campaign::bootstrap(tmp.path(), &fixture_baseline_dir()).expect("bootstrap");
    let roots = ensure_shared_roots(tmp.path()).expect("roots");
    let store = Store::open(&roots.db_path).expect("open");

    let main_head_before = store
        .query("SELECT hash FROM dolt_branches() WHERE name = 'main'", &[])
        .expect("branches")
        .first()
        .and_then(|r| r.get(0).and_then(|v| v.as_str().map(str::to_string)))
        .expect("main head");

    // Create + play a story branch: chronicle row, then checkpoint.
    store
        .create_story_branch("story-alpha")
        .expect("create branch");
    store.checkout("story-alpha").expect("checkout story");
    let record = ChronicleRecord {
        pass_id: "pass-1".to_string(),
        step_seq: 0,
        day: 1,
        scope: "story".to_string(),
        rtype: "opening".to_string(),
        payload: serde_json::json!({ "note": "story progress" }),
        visibility: Visibility::Player,
        provenance: Provenance::Simulated,
    };
    serious_tavern::chronicle::append(&store, &record).expect("append");
    store
        .checkpoint("pass-1", "story turn 1")
        .expect("checkpoint");
    assert_eq!(count_rows(&store, "chronicle"), 1);

    // Back on main: the chronicle is unchanged and main's head never moved.
    store.checkout("main").expect("checkout main");
    assert_eq!(count_rows(&store, "chronicle"), 0);
    let main_head_after = store
        .query("SELECT hash FROM dolt_branches() WHERE name = 'main'", &[])
        .expect("branches")
        .first()
        .and_then(|r| r.get(0).and_then(|v| v.as_str().map(str::to_string)))
        .expect("main head");
    assert_eq!(main_head_after, main_head_before, "main must not move");

    // The story branch still carries its own row.
    store.checkout("story-alpha").expect("checkout story again");
    assert_eq!(count_rows(&store, "chronicle"), 1);
}

#[test]
fn shared_writers_dedupe_by_content_hash() {
    let tmp = TempParent::new("shared-writers");
    let roots = ensure_shared_roots(tmp.path()).expect("roots");

    let name1 = write_shared_asset(&roots, "png", b"bytes-1").expect("asset 1");
    let name2 = write_shared_asset(&roots, ".png", b"bytes-1").expect("asset 2 dedupes");
    assert_eq!(name1, name2);
    assert_eq!(name1, format!("{}.png", sha256_hex(b"bytes-1")));
    write_shared_asset(&roots, "png", b"bytes-2").expect("asset 3");

    let jname = write_shared_journal(&roots, b"{\"pass\":\"p1\"}\n").expect("journal");
    assert!(roots.journal.join(&jname).is_file());
    // Invalid extension is rejected by the grammar guard.
    assert!(matches!(
        write_shared_asset(&roots, "BAD ext", b"x"),
        Err(CampaignError::Invalid(_))
    ));
}
