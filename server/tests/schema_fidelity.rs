//! 0015-T0c writer-side schema-fidelity pin (design §4.2 layer 2): the
//! store the SERVER actually creates must carry EXACTLY the statements
//! single-sourced in `serious_tavern_shared::schema` — the permanent
//! replacement for the deleted hand-mirrored `FULL_DDL` in mcp/common
//! test support. Catches any DDL hardcoded outside the shared module.
//!
//! Path: `campaign::bootstrap` is the only path that creates all 46
//! objects (45 from the store open chain + `baseline`, the one table
//! outside it). A fresh `characters` table is born complete (asset
//! columns included), so the 0007-T6 ALTER migration is a no-op here.
//! doltlite's `sqlite_master.sql` is a canonical re-serialization, not
//! the original text — comparison is normalized accordingly (see
//! [`normalize`]); the PRAGMA table_info fallback stays the escape hatch
//! if the sql column ever proves unusable (OQ-2).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::campaign;
use serious_tavern::store::Store;
use serious_tavern_shared::schema::APPLICATION_ORDER;

/// Test-scoped temp dir: unique per test (pid + counter + label), removed
/// on drop. Hand-rolled — no tempfile dep (minimal-deps rule); same
/// pattern as tests/bootstrap.rs.
struct TempParent {
    path: PathBuf,
}

impl TempParent {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-schema-fid-{}-{}-{}",
            std::process::id(),
            label,
            n
        ));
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

/// Comparison form of a schema statement. doltlite stores
/// `sqlite_master.sql` as a CANONICAL RE-SERIALIZATION of the parsed
/// schema — `IF NOT EXISTS` stripped, no space before `(` — not the
/// original text (observed in 0015-T0c). Reducing both sides to a
/// whitespace-free token stream with `IFNOTEXISTS` removed compares
/// exactly what the engine holds, while still catching any
/// wording/type/constraint drift. Blind spot: whitespace inside string
/// literals (none exist in this schema; the shared structural pins keep
/// the declared text byte-exact regardless).
fn normalize(sql: &str) -> String {
    let squashed: String = sql.chars().filter(|c| !c.is_whitespace()).collect();
    squashed.replace("IFNOTEXISTS", "")
}

/// The shared module's statement set: the 46 primitives via the canonical
/// application order — the single source every writer/reader compiles.
fn shared_statements() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for group in APPLICATION_ORDER {
        // group: &[&str]; .iter().copied() yields the &str statements.
        for stmt in group.iter().copied() {
            out.insert(normalize(stmt));
        }
    }
    out
}

#[test]
fn bootstrapped_store_creates_exactly_the_shared_schema() {
    let tmp = TempParent::new("writer");
    let roots = campaign::ensure_shared_roots(tmp.path()).expect("shared roots");
    campaign::bootstrap(tmp.path(), &fixture_baseline_dir()).expect("bootstrap");

    let store = Store::open(&roots.db_path).expect("open bootstrapped store");
    let actual: BTreeSet<String> = store
        .query("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL", &[])
        .expect("sqlite_master query")
        .into_iter()
        .map(|row| {
            normalize(
                row.get(0)
                    .and_then(|v| v.as_str())
                    .expect("sqlite_master.sql text"),
            )
        })
        .collect();

    assert_eq!(
        actual,
        shared_statements(),
        "store schema drifted from serious_tavern_shared::schema \
         (DDL hardcoded outside the shared module?)"
    );
}

/// 0016-T3 pin: the single-source chronicle column list must carry the
/// DDL's columns IN THE DDL'S ORDER — reordering either side fails here.
/// The server consumers (`pipeline/wiring.rs` CHRONICLE_COLUMNS,
/// `chronicle/record.rs` SELECT_COLUMNS) alias the same const, so this
/// pin covers the whole chain; the column name is the first whitespace
/// token of each DDL column line (no defaults/generated columns exist in
/// this schema — a structural drift would surface here or in the
/// statement-set test above).
#[test]
fn chronicle_column_list_matches_ddl_order() {
    let ddl = serious_tavern_shared::schema::CHRONICLE_TABLE;
    let open = ddl.find('(').expect("chronicle DDL opens a column list") + 1;
    let close = ddl.rfind(')').expect("chronicle DDL closes");
    let ddl_columns: Vec<&str> = ddl[open..close]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.split_whitespace().next().expect("named column"))
        .collect();
    let const_columns: Vec<&str> = serious_tavern_shared::schema::CHRONICLE_COLUMNS
        .split(',')
        .map(str::trim)
        .collect();
    assert_eq!(
        ddl_columns, const_columns,
        "chronicle column list drifted from the DDL order \
         (CHRONICLE_COLUMNS must match CHRONICLE_TABLE column-for-column)"
    );
}
