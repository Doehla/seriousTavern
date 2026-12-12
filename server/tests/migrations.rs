//! T7 integration suite: migration chain mechanics, registry validation,
//! tombstone reporting, too-new refusal, and format tolerance (§1.8),
//! per docs/tasks/t7-design.md's test matrix.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use serious_tavern::campaign::{self, Baseline};
use serious_tavern::ids::{self, EntityId, RefStatus};
use serious_tavern::migrations::{self, Migration, MigrationError};
use serious_tavern::store::{Store, StoreError};
use serious_tavern::tombstone;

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
            "st-mig-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        TempStore { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn manifest_value(store: &Store, key: &str) -> Option<String> {
    let rows = store
        .query(
            "SELECT value FROM manifest WHERE key = ?",
            &[doltlite::Value::Text(key.to_string())],
        )
        .expect("query manifest");
    rows.first()
        .and_then(|row| row.get(0))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid id")
}

fn noop(_store: &Store) -> Result<(), StoreError> {
    Ok(())
}

/// Matrix 1: v1→v2 injected chain applies once, marker lands, re-run is a
/// no-op returning the same version (idempotent).
#[test]
fn chain_v1_to_v2_applies_then_noops() {
    let tmp = TempStore::new("chain");
    let store = Store::create(tmp.path()).expect("create store");
    assert_eq!(
        manifest_value(&store, "schema_version").as_deref(),
        Some("1")
    );

    // Step writes a marker manifest row (DDL-style INSERT OR REPLACE).
    fn marker_up(store: &Store) -> Result<(), StoreError> {
        store
            .query(
                "INSERT OR REPLACE INTO manifest (key, value) VALUES ('marker', 'v2-set')",
                &[],
            )
            .map(|_| ())
    }
    let chain = [Migration {
        from: 1,
        to: 2,
        name: "add_marker",
        up: marker_up,
    }];

    let after = migrations::run(&store, &chain).expect("run chain");
    assert_eq!(after, 2);
    assert_eq!(manifest_value(&store, "marker").as_deref(), Some("v2-set"));
    assert_eq!(
        manifest_value(&store, "schema_version").as_deref(),
        Some("2")
    );

    // Second run: no step matches version 2 → no-op.
    let again = migrations::run(&store, &chain).expect("re-run");
    assert_eq!(again, 2);
    assert_eq!(manifest_value(&store, "marker").as_deref(), Some("v2-set"));
}

/// Matrix 2: invalid chains rejected (via run's registry gate); valid
/// contiguous chains accepted.
#[test]
fn registry_validation_rejects_bad_chains() {
    let tmp = TempStore::new("registry");
    let store = Store::create(tmp.path()).expect("create store");

    // Non-single-step.
    let bad = [Migration {
        from: 1,
        to: 3,
        name: "jump",
        up: noop,
    }];
    assert!(migrations::run(&store, &bad).is_err());

    // Gap: 3→4 after 1→2 never matches.
    let gap = [
        Migration {
            from: 1,
            to: 2,
            name: "a",
            up: noop,
        },
        Migration {
            from: 3,
            to: 4,
            name: "b",
            up: noop,
        },
    ];
    assert!(migrations::run(&store, &gap).is_err());

    // Duplicate from-version (overlap).
    let overlap = [
        Migration {
            from: 1,
            to: 2,
            name: "a",
            up: noop,
        },
        Migration {
            from: 1,
            to: 2,
            name: "a2",
            up: noop,
        },
    ];
    assert!(migrations::run(&store, &overlap).is_err());

    // Valid contiguous chain: accepted, runs to the top.
    let ok = [
        Migration {
            from: 1,
            to: 2,
            name: "a",
            up: noop,
        },
        Migration {
            from: 2,
            to: 3,
            name: "b",
            up: noop,
        },
    ];
    let v = migrations::run(&store, &ok).expect("valid chain");
    assert_eq!(v, 3);
}

/// Matrix 3: tombstone report — retired ≠ missing (§1.8); live ids absent;
/// tombstone wins over live per the ids.rs total/exhaustive rule.
#[test]
fn tombstone_report_classifies_retired_missing_live() {
    let tmp = TempStore::new("tomb");
    let store = Store::create(tmp.path()).expect("create store");
    let retired = id("item.weap.excalibur");
    let live_id = id("char.npc.alive-guy");
    let missing = id("lore.book.gone");

    tombstone::add(&store, &retired, "removed by GM").expect("add tombstone");
    assert_eq!(
        tombstone::get(&store, &retired).expect("get").as_deref(),
        Some("removed by GM")
    );
    // Idempotent re-add replaces the reason (OQ-5).
    tombstone::add(&store, &retired, "renamed").expect("re-add");
    assert_eq!(
        tombstone::get(&store, &retired).expect("get").as_deref(),
        Some("renamed")
    );
    assert_eq!(tombstone::get(&store, &missing).expect("get"), None);

    let live = ids::index_ids([&live_id]).expect("live index");
    let report = tombstone::report(&store, &live, &[&retired, &missing, &live_id]).expect("report");
    assert_eq!(report.entries.len(), 2);
    // Sorted by (status, id); RefStatus order: Resolved < Retired < Missing.
    assert_eq!(report.entries[0].status, RefStatus::Retired);
    assert_eq!(report.entries[0].id, retired);
    assert_eq!(report.entries[1].status, RefStatus::Missing);
    assert_eq!(report.entries[1].id, missing);

    // Tombstone wins over live: an id both live and tombstoned → Retired.
    tombstone::add(&store, &live_id, "dual").expect("tombstone live id");
    let report2 = tombstone::report(&store, &live, &[&live_id]).expect("report 2");
    assert_eq!(report2.entries.len(), 1);
    assert_eq!(report2.entries[0].status, RefStatus::Retired);
}

/// Matrix 4: too-new refusal — schema_version = SUPPORTED+1 → open fails
/// with `SchemaTooNew { found }` and the file is byte-identical afterwards
/// (never partially loaded; refusal is pre-write, §1.8).
#[test]
fn too_new_store_is_refused_and_file_untouched() {
    let tmp = TempStore::new("toone");
    let store = Store::create(tmp.path()).expect("create store");
    drop(store);

    // Bump schema_version to SUPPORTED+1 through a raw engine connection
    // (committed, so the next open sees it — same pattern as tests/store.rs).
    let target = migrations::SUPPORTED_SCHEMA_VERSION + 1;
    use doltlite::{Connection, Value};
    let conn = Connection::open(tmp.path()).expect("raw open");
    conn.execute(
        "UPDATE manifest SET value = ? WHERE key = 'schema_version'",
        &[Value::Text(target.to_string())],
    )
    .expect("bump schema_version");
    conn.execute("SELECT dolt_add('-A')", &[])
        .expect("stage bump");
    conn.query_row(
        "SELECT dolt_commit('-m', ?)",
        &[Value::Text("bump".to_string())],
    )
    .expect("commit bump");
    drop(conn);

    let before = fs::read(tmp.path()).expect("read bytes before open");
    match Store::open(tmp.path()) {
        Err(StoreError::SchemaTooNew { found }) => assert_eq!(found, target),
        Err(e) => panic!("expected SchemaTooNew, got {e}"),
        Ok(_) => panic!("expected SchemaTooNew, got Ok"),
    }
    let after = fs::read(tmp.path()).expect("read bytes after open");
    assert_eq!(
        before, after,
        "store file must be byte-identical after refusal"
    );
}

/// Matrix 5: format tolerance (§1.8) — serde's default skips unknown
/// fields: a baseline JSON with extra fields still loads, and unknown
/// manifest rows do not disturb key-addressed readers.
#[test]
fn unknown_fields_tolerated_in_baseline_and_manifest() {
    let path =
        std::env::temp_dir().join(format!("st-mig-baseline-{}-{}.json", std::process::id(), 7));
    let json = json!({
        "version": 1,
        "entities": [{
            "id": "char.npc.alive-guy",
            "kind": "npc",
            "payload": {"name": "Guy"},
            "future_field": 42
        }],
        "opening": {"message": "It begins.", "mood": "grim"},
        "default_selections": {
            "ruleset": "r", "prompt_config": "p",
            "calendar_module": "c", "scene_tracker": "s"
        },
        "future_top_level": {"anything": true}
    });
    fs::write(&path, serde_json::to_vec_pretty(&json).expect("encode")).expect("write");
    let raw = fs::read_to_string(&path).expect("read");
    let baseline = Baseline::parse(&raw).expect("tolerant load");
    fs::remove_file(&path).expect("cleanup");
    assert_eq!(baseline.version, 1);
    assert_eq!(baseline.entities.len(), 1);
    assert_eq!(baseline.opening.message, "It begins.");

    // Unknown manifest rows are ignored by key-addressed readers.
    let tmp = TempStore::new("fmt-manifest");
    let store = Store::create(tmp.path()).expect("create store");
    store
        .query(
            "INSERT OR REPLACE INTO manifest (key, value) VALUES ('future.key', 'x')",
            &[],
        )
        .expect("insert unknown manifest key");
    assert_eq!(
        campaign::manifest_get(&store, "future.key").expect("get unknown"),
        Some("x".to_string())
    );
    assert_eq!(
        campaign::manifest_get(&store, "campaign.id").expect("get known"),
        None
    );
}

/// Error path (review L2, OQ-6): a failing `up` surfaces as
/// `MigrationError::Step` and leaves the manifest version stale; the
/// same chain re-run after the fault clears converges (re-run safety).
#[test]
fn failing_step_keeps_version_stale_then_converges() {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    fn flaky_up(_store: &Store) -> Result<(), StoreError> {
        if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(StoreError::Sql("simulated step failure".into()));
        }
        Ok(())
    }
    let tmp = TempStore::new("flaky");
    let store = Store::create(tmp.path()).expect("create store");
    let chain = [Migration {
        from: 1,
        to: 2,
        name: "flaky",
        up: flaky_up,
    }];

    match migrations::run(&store, &chain) {
        Err(MigrationError::Step { step, .. }) => assert_eq!(step, "flaky"),
        other => panic!("expected Step error, got {other:?}"),
    }
    // Version stays stale after the failed step (OQ-6).
    assert_eq!(
        manifest_value(&store, "schema_version").as_deref(),
        Some("1")
    );

    // Fault cleared (second call): the same chain now converges to v2.
    let v = migrations::run(&store, &chain).expect("re-run converges");
    assert_eq!(v, 2);
    assert_eq!(
        manifest_value(&store, "schema_version").as_deref(),
        Some("2")
    );
}
