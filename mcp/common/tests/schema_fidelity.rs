//! 0015-T0c reader-side schema-fidelity pin (design §4.2 layer 3): the
//! schema the MCP readers seed through `TempStore::open_rw` (the shared
//! `FULL_DDL` batch) must equal the shared module's statement set —
//! guarding the render/order path the readers actually use, now that the
//! 214-line hand-mirrored support `FULL_DDL` is gone and support imports
//! `serious_tavern_shared::schema::FULL_DDL` instead.

use std::collections::BTreeSet;

use serious_tavern_shared::schema::APPLICATION_ORDER;

mod support;

use support::TempStore;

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
fn reader_seed_creates_exactly_the_shared_schema() {
    let tmp = TempStore::new("schema-fidelity");
    let conn = tmp.open_rw();

    let actual: BTreeSet<String> = conn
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
        "reader seed schema drifted from serious_tavern_shared::schema \
         (FULL_DDL render/order path?)"
    );
}
