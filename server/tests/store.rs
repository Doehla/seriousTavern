//! Integration tests for the DoltLite-backed store (task 0002, T3).
//!
//! Covers: lifecycle (create/open, format+schema guards), the write →
//! checkpoint barrier (persist/abort/delete semantics), the ref registry
//! (checkpoint/tag/branch + resolution), rewind content truncation, the §4
//! identity property (content hashes stable across reopen; commit hashes
//! never identity), and the executor driving `flow::run` (effects land at
//! the caller-driven barrier; failed passes leave nothing committed; the
//! restore hook discards divergent state before replay).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value as JsonValue, json};

use serious_tavern::flow::{self, Effect, FlowError, Outcome, Pass, Stage};
use serious_tavern::store::executor::DoltStoreExecutor;
use serious_tavern::store::refs::{RefError, RefKind, RefName};
use serious_tavern::store::{Store, StoreError, StoreWrite, WriteOp, probe_format};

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
            "st-store-{}-{}-{}.doltlite",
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
        Store::create(&self.path).expect("Store::create")
    }

    fn open(&self) -> Store {
        Store::open(&self.path).expect("Store::open")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// A complete chronicle row (every column is NOT NULL in bootstrap DDL).
fn chronicle_row(id: &str, pass_id: &str) -> JsonValue {
    json!({
        "id": id,
        "pass_id": pass_id,
        "step_seq": 0,
        "day": 1,
        "scope": "test",
        "type": "test-event",
        "payload": "{}",
        "visibility": "public",
        "provenance": "unit-test",
    })
}

/// An INSERT StoreWrite carrying one chronicle row.
fn insert_chronicle(id: &str, pass_id: &str) -> StoreWrite {
    StoreWrite {
        table: "chronicle".to_string(),
        op: WriteOp::Insert,
        row: chronicle_row(id, pass_id),
    }
}

/// COUNT(*) through a raw engine connection (committed state only).
fn raw_count(path: &Path, count_sql: &str) -> i64 {
    use doltlite::Connection;
    let conn = Connection::open(path).expect("raw open");
    conn.query_row(count_sql, &[])
        .expect("count")
        .and_then(|row| row.get(0).and_then(|v| v.as_i64()))
        .expect("integer count")
}

#[test]
fn create_open_roundtrip_and_format_probe() {
    let tmp = TempStore::new("roundtrip");
    let store = tmp.create();
    drop(store);

    // Reopening a created store works; the probe sees the v12 container.
    let store = tmp.open();
    assert!(store.list_refs(None).expect("list_refs").is_empty());
    drop(store);

    let info = probe_format(tmp.path()).expect("probe_format");
    assert_eq!(info.version, 12);
    assert_eq!(info.magic, [0x43, 0x54, 0x4c, 0x44]); // 'DLTC'
}

#[test]
fn staged_write_persists_across_reopen_at_checkpoint() {
    let tmp = TempStore::new("persist");
    let store = tmp.create();
    store.begin().expect("begin");
    store
        .apply_write(&insert_chronicle("row-1", "pass-1"))
        .expect("apply_write");
    let info = store
        .checkpoint("pass-1", "test barrier")
        .expect("checkpoint");
    let hash_at_commit = info.content_hashes["chronicle"].clone();
    assert!(!hash_at_commit.is_empty());
    drop(store);

    // Reopen: the committed content hash is stable at the commit rev (§4).
    let store = tmp.open();
    let hash_reopened = store
        .table_content_hash("chronicle", &info.commit_hash)
        .expect("hash after reopen");
    assert_eq!(hash_at_commit, hash_reopened);
}

#[test]
fn abort_discards_staged_write() {
    let tmp = TempStore::new("abort");
    let store = tmp.create();
    store.begin().expect("begin");
    store
        .apply_write(&insert_chronicle("row-1", "pass-0"))
        .expect("apply");
    let base = store.checkpoint("pass-0", "baseline").expect("checkpoint");
    let base_hash = base.content_hashes["chronicle"].clone();
    // Stage a second row, then abort: nothing beyond the baseline commits.
    store.begin().expect("begin 2");
    store
        .apply_write(&insert_chronicle("row-2", "pass-1"))
        .expect("apply 2");
    store.abort().expect("abort");
    let hash_after = store.table_content_hash("chronicle", "HEAD").expect("hash");
    assert_eq!(
        base_hash, hash_after,
        "abort must leave committed content untouched"
    );
}

#[test]
fn ref_registry_checkpoint_tag_branch() {
    let tmp = TempStore::new("refs");
    let store = tmp.create();
    store.begin().expect("begin");
    store
        .apply_write(&insert_chronicle("row-1", "pass-1"))
        .expect("apply");
    let info = store.checkpoint("pass-1", "cp").expect("checkpoint");

    // The checkpoint ref resolves to the barrier's commit.
    let ckpt = store.resolve(&info.ref_name).expect("resolve checkpoint");
    assert_eq!(ckpt.kind, RefKind::Checkpoint);
    assert_eq!(ckpt.commit_hash, info.commit_hash);

    // Tag + branch anchored at the checkpoint.
    let tag = store.create_tag("slot-a", &ckpt).expect("create_tag");
    assert_eq!(tag.kind, RefKind::Tag);
    assert_eq!(tag.commit_hash, ckpt.commit_hash);
    let branch = store.create_branch("fork-1", &ckpt).expect("create_branch");
    assert_eq!(branch.kind, RefKind::Branch);

    // Explicit name-resolution round-trips (locks in AC2).
    assert_eq!(store.resolve(&tag.name).expect("resolve tag"), tag);
    assert_eq!(store.resolve(&branch.name).expect("resolve branch"), branch);

    // Kind-filtered listing + full listing.
    assert_eq!(
        store
            .list_refs(Some(RefKind::Checkpoint))
            .expect("list ckpt")
            .len(),
        1
    );
    assert_eq!(
        store
            .list_refs(Some(RefKind::Tag))
            .expect("list tags")
            .len(),
        1
    );
    assert_eq!(
        store
            .list_refs(Some(RefKind::Branch))
            .expect("list branches")
            .len(),
        1
    );
    assert_eq!(store.list_refs(None).expect("list all").len(), 3);

    // Unregistered ref ⇒ named Unknown.
    let missing = RefName::parse("save.checkpoint.nothing").expect("parse");
    match store.resolve(&missing) {
        Err(StoreError::Ref(RefError::Unknown(raw))) => {
            assert_eq!(raw, "save.checkpoint.nothing");
        }
        other => panic!("expected Unknown, got {other:?}"),
    }
}

#[test]
fn rewind_restores_prior_content() {
    let tmp = TempStore::new("rewind");
    let store = tmp.create();
    store.begin().expect("begin");
    store
        .apply_write(&insert_chronicle("row-1", "pass-1"))
        .expect("apply 1");
    let base = store
        .checkpoint("pass-1", "baseline")
        .expect("checkpoint 1");
    let base_hash = base.content_hashes["chronicle"].clone();

    // Diverge: a second committed row.
    store
        .apply_write(&insert_chronicle("row-2", "pass-2"))
        .expect("apply 2");
    let later = store.checkpoint("pass-2", "diverge").expect("checkpoint 2");
    let later_hash = later.content_hashes["chronicle"].clone();
    assert_ne!(base_hash, later_hash, "precondition: content diverged");

    // Rewind truncates the working set back to the checkpoint's content.
    store.abort().expect("close post-barrier txn");
    store.rewind(&base.ref_name).expect("rewind");
    let working = store
        .table_content_hash("chronicle", "WORKING")
        .expect("working hash");
    assert_eq!(base_hash, working, "rewind must restore the ref's content");
}

#[test]
fn identity_content_hashes_stable_commit_hashes_never_identity() {
    let tmp = TempStore::new("identity");
    let store = tmp.create();
    store.begin().expect("begin");
    store
        .apply_write(&insert_chronicle("row-1", "pass-1"))
        .expect("apply");
    let info1 = store.checkpoint("pass-1", "first").expect("checkpoint 1");
    // No writes since the barrier: an empty commit still gets a NEW commit
    // hash but identical content.
    let info2 = store.checkpoint("pass-2", "empty").expect("checkpoint 2");
    assert_ne!(
        info1.commit_hash, info2.commit_hash,
        "commits are never identity"
    );
    let h1 = store
        .table_content_hash("chronicle", &info1.commit_hash)
        .expect("h1");
    let h2 = store
        .table_content_hash("chronicle", &info2.commit_hash)
        .expect("h2");
    assert_eq!(h1, h2, "equal content ⇒ equal content hash");
    drop(store);

    // Content hashes are stable across close/reopen at the same commit rev.
    let reopened = tmp.open();
    let h_again = reopened
        .table_content_hash("chronicle", &info1.commit_hash)
        .expect("reopen hash");
    assert_eq!(h1, h_again, "content hashes must survive reopen");
}

#[test]
fn format_guards_refuse_foreign_and_too_new_files() {
    // A stock SQLite file is refused as not-DoltLite.
    let sqlite_path =
        std::env::temp_dir().join(format!("st-store-{}-sqlite.doltlite", std::process::id()));
    fs::write(&sqlite_path, b"SQLite format 3\0padding-padding").expect("write sqlite stub");
    match Store::open(&sqlite_path) {
        Err(StoreError::NotDoltLiteFile { .. }) => {}
        Err(e) => panic!("expected NotDoltLiteFile, got {e}"),
        Ok(_) => panic!("expected NotDoltLiteFile, got Ok"),
    }
    let _ = fs::remove_file(&sqlite_path);

    // A real v12 store re-stamped to version 13 is refused, naming the found
    // version (§1.7/§1.8 — no partial loads).
    let tmp = TempStore::new("stamp13");
    drop(tmp.create());
    let mut bytes = fs::read(tmp.path()).expect("read store file");
    bytes[4] = 13; // version byte at offset 4 (§1.8 header)
    fs::write(tmp.path(), &bytes).expect("restamp");
    match Store::open(tmp.path()) {
        Err(StoreError::FormatVersionRefused { found }) => assert_eq!(found, 13),
        Err(e) => panic!("expected FormatVersionRefused, got {e}"),
        Ok(_) => panic!("expected FormatVersionRefused, got Ok"),
    }
}

#[test]
fn schema_too_new_is_refused_with_found_version() {
    let tmp = TempStore::new("schema2");
    drop(tmp.create());

    // Bump the manifest schema-version row to '2' through a raw engine
    // connection (committed, so the next open sees it).
    use doltlite::{Connection, Value};
    let conn = Connection::open(tmp.path()).expect("raw open");
    conn.execute(
        "UPDATE manifest SET value = '2' WHERE key = 'schema_version'",
        &[],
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

    match Store::open(tmp.path()) {
        Err(StoreError::SchemaTooNew { found }) => assert_eq!(found, 2),
        Err(e) => panic!("expected SchemaTooNew, got {e}"),
        Ok(_) => panic!("expected SchemaTooNew, got Ok"),
    }
}

// --- executor × flow integration (§9.2) --------------------------------------

/// Stage emitting one StoreWrite effect (OQ-5 payload shape).
fn stage_write(_: &()) -> Result<((), Vec<Effect>), FlowError> {
    Ok((
        (),
        vec![Effect::StoreWrite(json!({
            "table": "chronicle",
            "op": "insert",
            "row": chronicle_row("exec-row", "pass-x"),
        }))],
    ))
}

/// Stage that always fails at the stage level (§5).
fn stage_boom(_: &()) -> Result<((), Vec<Effect>), FlowError> {
    Err(FlowError::StageFailed {
        step: "boom",
        message: "deliberate test failure".to_string(),
    })
}

#[test]
fn executor_drives_flow_and_caller_barrier_persists() {
    let tmp = TempStore::new("exec-ok");
    let store = tmp.create();
    let pass = Pass {
        name: "t3-exec",
        stages: vec![Stage {
            name: "write",
            run: stage_write,
        }],
    };
    let mut executor = DoltStoreExecutor::new(&store);
    let outcome = flow::run(&pass, "pass-x", (), &mut executor);
    assert!(matches!(outcome, Outcome::Success { .. }));

    // Committing is the CALLER's job: the barrier lands the staged row.
    let info = store.checkpoint("pass-x", "barrier").expect("checkpoint");
    assert!(!info.content_hashes["chronicle"].is_empty());

    use doltlite::Connection;
    let conn = Connection::open(tmp.path()).expect("raw open");
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM chronicle", &[])
        .expect("count")
        .and_then(|row| row.get(0).and_then(|v| v.as_i64()))
        .expect("integer count");
    assert_eq!(count, 1, "the staged row must be committed at the barrier");
}

#[test]
fn failed_pass_commits_nothing() {
    let tmp = TempStore::new("exec-fail");
    let store = tmp.create();
    let pass = Pass {
        name: "t3-fail",
        stages: vec![
            Stage {
                name: "write",
                run: stage_write,
            },
            Stage {
                name: "boom",
                run: stage_boom,
            },
        ],
    };
    let mut executor = DoltStoreExecutor::new(&store);
    let outcome = flow::run(&pass, "pass-x", (), &mut executor);
    match &outcome {
        Outcome::Failed(failure) => {
            assert_eq!(failure.step, "boom");
            assert_eq!(failure.step_seq, 1);
        }
        other => panic!("expected Failed, got {other:?}"),
    }

    // The failed pass never reaches a barrier: nothing is committed even
    // though the executor's transaction may still hold staged rows.
    use doltlite::Connection;
    let conn = Connection::open(tmp.path()).expect("raw open");
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM chronicle", &[])
        .expect("count")
        .and_then(|row| row.get(0).and_then(|v| v.as_i64()))
        .expect("integer count");
    assert_eq!(count, 0, "a failed pass must never commit");
}

#[test]
fn restore_hook_truncates_divergent_state_before_replay() {
    let tmp = TempStore::new("restore");
    let store = tmp.create();

    // Baseline committed under the pass's checkpoint ref.
    store.begin().expect("begin");
    store
        .apply_write(&insert_chronicle("base-row", "pass-r"))
        .expect("apply base");
    let baseline = store.checkpoint("pass-r", "baseline").expect("checkpoint");
    let base_hash = baseline.content_hashes["chronicle"].clone();

    // A failed attempt: stage 0 stages a divergent row, stage 1 fails.
    let pass = Pass {
        name: "t3-restore",
        stages: vec![
            Stage {
                name: "write",
                run: stage_write,
            },
            Stage {
                name: "boom",
                run: stage_boom,
            },
        ],
    };
    let mut executor = DoltStoreExecutor::new(&store);
    let failed = flow::run(&pass, "pass-r", (), &mut executor);
    assert!(matches!(failed, Outcome::Failed(_)));

    // Recovery: restore() must abort the stale txn and rewind to the
    // checkpoint before replay; the replay fails again at "boom"
    // (deterministic), so the observable contract is the truncated state.
    let recovered = flow::recover(&pass, failed, &mut executor);
    match &recovered {
        Outcome::Failed(failure) => assert_eq!(failure.step, "boom"),
        other => panic!("expected Failed after replay, got {other:?}"),
    }

    // Committed content is exactly the baseline: the divergent row was
    // truncated, never committed.
    use doltlite::Connection;
    let conn = Connection::open(tmp.path()).expect("raw open");
    let (count, id): (i64, String) = conn
        .query_row("SELECT COUNT(*), MAX(id) FROM chronicle", &[])
        .expect("query")
        .and_then(|row| Some((row.get(0)?.as_i64()?, row.get(1)?.as_str()?.to_string())))
        .expect("typed row");
    assert_eq!(count, 1);
    assert_eq!(id, "base-row");
    let working = store
        .table_content_hash("chronicle", "WORKING")
        .expect("working");
    assert_eq!(base_hash, working, "working set must match the checkpoint");
}

#[test]
fn delete_removes_rows_including_null_columns() {
    let tmp = TempStore::new("delete");
    let store = tmp.create();
    let count_chronicle = "SELECT COUNT(*) FROM chronicle";
    let count_null_row = "SELECT COUNT(*) FROM save_refs WHERE name = 'save.tag.del-null'";

    // Update-as-delete+insert (OQ-5): swap a chronicle row's payload via
    // a full-row delete + insert inside one staged transaction.
    let mut v1 = chronicle_row("del-1", "pass-d");
    v1["payload"] = json!("v1");
    let mut v2 = v1.clone();
    v2["payload"] = json!("v2");

    store.begin().expect("begin");
    store
        .apply_write(&StoreWrite {
            table: "chronicle".to_string(),
            op: WriteOp::Insert,
            row: v1.clone(),
        })
        .expect("insert v1");
    store.checkpoint("pass-d", "v1").expect("checkpoint v1");
    assert_eq!(raw_count(tmp.path(), count_chronicle), 1);
    store.begin().expect("begin 2");
    store
        .apply_write(&StoreWrite {
            table: "chronicle".to_string(),
            op: WriteOp::Delete,
            row: v1,
        })
        .expect("delete v1");
    store
        .apply_write(&StoreWrite {
            table: "chronicle".to_string(),
            op: WriteOp::Insert,
            row: v2,
        })
        .expect("insert v2");
    store.checkpoint("pass-d", "v2").expect("checkpoint v2");
    assert_eq!(
        raw_count(tmp.path(), count_chronicle),
        1,
        "update-as-delete+insert must leave exactly one row"
    );
    // NULL-safe delete: save_refs.pass_id is nullable; a full-row delete
    // must match rows carrying JSON nulls (`IS ?`, never plain `= ?`).
    let null_row = json!({
        "name": "save.tag.del-null",
        "kind": "tag",
        "slug": "del-null",
        "pass_id": JsonValue::Null,
        "commit_hash": "a".repeat(40),
        "content_hashes": "{}",
    });
    store.begin().expect("begin 3");
    store
        .apply_write(&StoreWrite {
            table: "save_refs".to_string(),
            op: WriteOp::Insert,
            row: null_row.clone(),
        })
        .expect("insert null row");
    store
        .checkpoint("pass-d", "null-insert")
        .expect("checkpoint 3");
    assert_eq!(raw_count(tmp.path(), count_null_row), 1);

    store.begin().expect("begin 4");
    store
        .apply_write(&StoreWrite {
            table: "save_refs".to_string(),
            op: WriteOp::Delete,
            row: null_row,
        })
        .expect("delete null row");
    store
        .checkpoint("pass-d", "null-delete")
        .expect("checkpoint 4");
    assert_eq!(
        raw_count(tmp.path(), count_null_row),
        0,
        "NULL-column delete must match"
    );
}

// --- story branches (task 0003 T2: story = branch, identity = branch name) ----

/// Create + one committed checkpoint so HEAD (`main`) has a commit.
/// Returns (store, main head hash, checkpoint ref name).
fn committed_store(tmp: &TempStore) -> (Store, String, String) {
    let store = tmp.create();
    store.begin().expect("begin");
    store
        .apply_write(&insert_chronicle("row-story", "pass-s"))
        .expect("apply");
    let info = store.checkpoint("pass-s", "cp").expect("checkpoint");
    (store, info.commit_hash, info.ref_name.as_str().to_string())
}

#[test]
fn story_branch_create_checkout_roundtrip() {
    let tmp = TempStore::new("story-roundtrip");
    let (store, main_head, ref_name) = committed_store(&tmp);
    assert_eq!(store.active_branch_name().expect("active"), "main");

    store
        .create_story_branch("story-alpha")
        .expect("create story");
    assert_eq!(store.active_branch_name().expect("active"), "story-alpha");
    // Branch point == main's head; the registry is per-branch, so a
    // fresh story branch starts with an empty ref view.
    let stories = store.list_story_branches().expect("list");
    assert_eq!(stories.len(), 1);
    assert_eq!(stories[0].name, "story-alpha");
    assert_eq!(stories[0].commit_hash, main_head);
    let baseline = RefName::parse(&ref_name).expect("parse");
    assert!(
        matches!(
            store.resolve(&baseline),
            Err(StoreError::Ref(RefError::Unknown(_)))
        ),
        "fresh story branch starts with an empty ref registry"
    );

    // A checkpoint made during play lands on this story's branch.
    store.begin().expect("begin");
    store
        .apply_write(&insert_chronicle("row-alpha", "pass-a"))
        .expect("apply");
    let alpha = store.checkpoint("pass-a", "cp").expect("checkpoint");
    let alpha_ref = RefName::parse(alpha.ref_name.as_str()).expect("parse");
    assert!(store.resolve(&alpha_ref).is_ok(), "story sees own ref");

    // Back to the baseline: main's own registry is restored; the story's
    // refs stay scoped to the story branch (no cross-story visibility).
    store.checkout("main").expect("checkout main");
    assert_eq!(store.active_branch_name().expect("active"), "main");
    let back = store.resolve(&baseline).expect("main registry restored");
    assert_eq!(back.commit_hash, main_head, "main head unchanged");
    assert!(
        store.resolve(&alpha_ref).is_err(),
        "story refs invisible on main"
    );

    // And back to the story: its registry persists across switches.
    store.checkout("story-alpha").expect("back to story");
    assert!(store.resolve(&alpha_ref).is_ok(), "story registry persists");
}

#[test]
fn story_checkout_switches_between_stories() {
    let tmp = TempStore::new("story-switch");
    let (store, _, _) = committed_store(&tmp);
    store.create_story_branch("story-one").expect("create one");
    store.checkout("main").expect("back to main");
    store.create_story_branch("story-two").expect("create two");
    store.checkout("story-one").expect("switch one");
    assert_eq!(store.active_branch_name().expect("active"), "story-one");
    store.checkout("story-two").expect("switch two");
    assert_eq!(store.active_branch_name().expect("active"), "story-two");
}

#[test]
fn list_story_branches_filters_main_and_save_refs() {
    let tmp = TempStore::new("story-list");
    let (store, head, ref_name) = committed_store(&tmp);
    let ckpt = store
        .resolve(&RefName::parse(&ref_name).expect("parse"))
        .expect("resolve");
    store.create_tag("slot-a", &ckpt).expect("tag");
    store
        .create_branch("fork-1", &ckpt)
        .expect("registry branch");
    store.create_story_branch("story-b").expect("story b");
    store.checkout("main").expect("main");
    store.create_story_branch("story-a").expect("story a");

    let stories = store.list_story_branches().expect("list");
    let names: Vec<&str> = stories.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["story-a", "story-b"], "sorted, filtered");
    assert!(
        stories.iter().all(|s| s.commit_hash == head),
        "both branch off the same baseline commit"
    );
}

#[test]
fn story_checkout_unknown_is_sql_error() {
    let tmp = TempStore::new("story-unknown");
    let (store, _, _) = committed_store(&tmp);
    match store.checkout("no-such-story") {
        Err(StoreError::Sql(_)) => {}
        other => panic!("expected Sql, got {other:?}"),
    }
    // The failed checkout leaves the store usable and the file intact.
    assert_eq!(store.active_branch_name().expect("active"), "main");
    drop(store);
    let reopened = tmp.open();
    assert_eq!(reopened.active_branch_name().expect("active"), "main");
}

#[test]
fn story_duplicate_create_is_sql_error() {
    let tmp = TempStore::new("story-dup");
    let (store, _, _) = committed_store(&tmp);
    store.create_story_branch("story-x").expect("first");
    store.checkout("main").expect("main");
    match store.create_story_branch("story-x") {
        Err(StoreError::Sql(_)) => {}
        other => panic!("expected Sql, got {other:?}"),
    }
}

#[test]
fn invalid_story_names_are_named_errors() {
    let tmp = TempStore::new("story-invalid");
    let (store, _, _) = committed_store(&tmp);
    let bad: Vec<String> = vec![
        String::new(),
        "main".to_string(),
        "save.x".to_string(),
        "BAD".to_string(),
        "a--b".to_string(),
        // 40-char lowercase hex — hash-shaped, not over-length.
        "0123456789abcdef0123456789abcdef01234567".to_string(),
        "a".repeat(40),
    ];
    for name in &bad {
        match store.create_story_branch(name) {
            Err(StoreError::BadStoryName { raw }) => assert_eq!(raw, name.as_str()),
            other => panic!("expected BadStoryName for {name:?}, got {other:?}"),
        }
        if name != "main" {
            match store.checkout(name) {
                Err(StoreError::BadStoryName { raw }) => assert_eq!(raw, name.as_str()),
                other => panic!("expected BadStoryName for {name:?}, got {other:?}"),
            }
        }
    }
    // `checkout("main")` itself stays legal (baseline switch).
    store.checkout("main").expect("checkout main");
}
