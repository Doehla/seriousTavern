//! 0011-T2: the read-only store contract the MCP query surface runs on
//! — `mcp_common::ReadOnlyStore` opens the store file READ-ONLY, so
//! engine-level writes are rejected while reads succeed, including rows
//! staged through the harness's own DALs before any commit (the fixture
//! contract every MCP suite relies on: seed via the server DALs, query
//! via the RO view, no commit step).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use serious_tavern::chronicle::{ChronicleRecord, Provenance, Visibility};
use serious_tavern::store::Store;

use mcp_common::store::ReadOnlyStore;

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
            "st-mcp-readonly-{}-{}-{}.doltlite",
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

/// The RO open coexists with the live RW harness connection, and reads
/// see DAL-staged rows BEFORE any commit — and stay correct after one.
#[test]
fn ro_open_sees_staged_writes_while_rw_connection_is_alive() {
    let tmp = TempStore::new("visibility");
    let store = tmp.create();

    // Seed through the harness DALs (staged transactions, uncommitted).
    serious_tavern::chronicle::append(
        &store,
        &ChronicleRecord {
            pass_id: "ro-contract".to_string(),
            step_seq: 0,
            day: 1,
            scope: "rocontract".to_string(),
            rtype: "ro.note".to_string(),
            payload: json!({ "note": "staged" }),
            visibility: Visibility::Player,
            provenance: Provenance::Simulated,
        },
    )
    .expect("chronicle append");
    serious_tavern::campaign::set_manifest(&store, "ro.key", "ro.value").expect("set_manifest");

    // RO open WHILE the RW Store connection is still alive.
    let ro = ReadOnlyStore::open(tmp.path()).expect("RO open while RW alive");

    // Reads succeed and see the staged rows — no commit required. The
    // manifest assertion matches the exact value in SQL (no engine-Value
    // surface needed here).
    let rows = ro
        .query("SELECT id FROM chronicle", &[])
        .expect("chronicle read via RO");
    assert_eq!(
        rows.len(),
        1,
        "staged chronicle row must be visible to RO readers before commit"
    );
    let rows = ro
        .query(
            "SELECT key FROM manifest WHERE key = 'ro.key' AND value = 'ro.value'",
            &[],
        )
        .expect("manifest read via RO");
    assert_eq!(
        rows.len(),
        1,
        "staged manifest row must be visible to RO readers before commit"
    );

    // After the writer commits, the RO view still reads correctly.
    store.commit("ro-seed").expect("commit");
    let rows = ro
        .query("SELECT id FROM chronicle", &[])
        .expect("chronicle read via RO after commit");
    assert_eq!(rows.len(), 1, "committed chronicle row must remain visible");
}

/// The engine refuses writes on the RO connection — the structural
/// guarantee behind "the MCP query surface never mutates state".
#[test]
fn ro_connection_rejects_writes_at_the_engine() {
    let tmp = TempStore::new("write-reject");
    let _store = tmp.create();
    let ro = ReadOnlyStore::open(tmp.path()).expect("RO open");

    let w = ro
        .connection()
        .execute("INSERT INTO manifest (key, value) VALUES ('x', 'y')", &[]);
    let err = w.expect_err("RO write must be rejected");
    assert_eq!(err.code, 8, "SQLITE_READONLY is engine error code 8");
    assert!(
        err.message.contains("readonly"),
        "unexpected rejection message: {}",
        err.message
    );
}

/// A missing store file is a NAMED error, and the failed open creates
/// nothing on disk (the RO open never carries a CREATE flag).
#[test]
fn ro_open_of_missing_path_is_named_and_creates_nothing() {
    let tmp = TempStore::new("missing");
    let err = match ReadOnlyStore::open(tmp.path()) {
        Ok(_) => panic!("missing path must fail"),
        Err(e) => e,
    };
    assert_eq!(
        err.to_string(),
        "sql error: unable to open database file",
        "the missing-path refusal must be the named store error"
    );
    assert!(
        !tmp.path().exists(),
        "failed RO open must not create the store file"
    );
}
