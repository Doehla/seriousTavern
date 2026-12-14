//! Integration tests for the §6.3 memory store tables (task 0009-T3).
//!
//! Covers the brief's 10-point test plan: lifecycle convergence (four
//! tables, schema_version '1', idempotent re-run), the write path
//! (abort discards, checkpoint durable), rewind (embeddings versioned
//! WITH data — salience/summaries roll back likewise), backfill
//! idempotency (content-hash gate, one row per (kind,id)), the dim
//! contract (pin/mismatch/corrupt-cell refusals), salience round-trip +
//! `list_salience_at_least` filtering, summary provenance (source_ids
//! drill-down, tier {1,2,3} validation, derived-id grammar), soul
//! upsert-replaces + the compression exemption (souls never in
//! summaries), no side files, and fixed-corpus `cosine_similarity`.
//! Deterministic: fixed inputs only, no network/wall-clock (D4).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;

use serious_tavern::memory::{
    MemoryError, Salience, SoulRecord, SummaryRecord, UnitKind, cosine_similarity, create_summary,
    embedding_unchanged, ensure_tables, get_embedding, get_salience, get_soul, get_summaries,
    list_embeddings, list_salience_at_least, list_summaries, put_embedding, set_salience,
    summary_sources, upsert_soul,
};
use serious_tavern::store::Store;

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule,
/// store.rs fixture precedent).
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-memory-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        TempStore { path }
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

/// `manifest` value by key (schema_version probe, migrations.rs test
/// precedent — `Store::schema_version` is private).
fn manifest_value(store: &Store, key: &str) -> Option<String> {
    let rows = store
        .query(
            "SELECT value FROM manifest WHERE key = ?",
            &[Value::Text(key.to_string())],
        )
        .expect("query manifest");
    rows.first()
        .and_then(|row| row.get(0))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// COUNT(*) of one table (raw SQL through the store channel).
fn count(store: &Store, table: &str) -> i64 {
    let rows = store
        .query(&format!("SELECT COUNT(*) FROM {table}"), &[])
        .expect("count");
    rows[0]
        .get(0)
        .and_then(|v| v.as_i64())
        .expect("count value")
}

/// Sorted file names under `dir` (the no-side-files probe).
fn dir_listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
}

/// A minimal [`SummaryRecord`] with derived `{pass_id}#{step_seq}` id
/// (chronicle record-id pattern, A3) and chronicle-id provenance.
fn tier1_summary(summary_id: &str, source_ids: &[&str]) -> SummaryRecord {
    SummaryRecord {
        summary_id: summary_id.to_string(),
        tier: 1,
        scope: None,
        content: format!("digest of {summary_id}"),
        content_hash: format!("hash-of-{summary_id}"),
        source_ids: source_ids.iter().map(|s| s.to_string()).collect(),
        day: 3,
    }
}

// --- 1. convergence (D-6: additive ensure_tables, no schema bump) ------------

#[test]
fn memory_tables_converge_on_create_open_and_rerun() {
    let tmp = TempStore::new("converge");
    let store = tmp.create();

    // All four tables exist after create.
    for name in [
        "unit_embeddings",
        "unit_salience",
        "summaries",
        "soul_records",
    ] {
        let rows = store
            .query(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?",
                &[Value::Text(name.to_string())],
            )
            .expect("sqlite_master probe");
        assert_eq!(rows.len(), 1, "table `{name}` missing after create");
    }
    // Additive convergence: schema_version stays '1' (OQ-2 ruling B).
    assert_eq!(
        manifest_value(&store, "schema_version").as_deref(),
        Some("1")
    );

    // Re-running ensure_tables is a no-op: existing data survives.
    put_embedding(&store, UnitKind::Lore, "lore-1", "hash-a", &[0.5, -0.25]).expect("put");
    ensure_tables(&store).expect("re-run ensure_tables");
    assert!(
        get_embedding(&store, UnitKind::Lore, "lore-1")
            .expect("get")
            .is_some()
    );

    // Reopen: tables converge again (idempotent), data durable.
    drop(store);
    let store = tmp.open();
    let rows = store
        .query("SELECT name FROM sqlite_master WHERE type = 'table'", &[])
        .expect("tables probe");
    let tables: Vec<String> = rows
        .iter()
        .filter_map(|r| r.get(0).and_then(|v| v.as_str()))
        .map(str::to_string)
        .collect();
    for name in [
        "unit_embeddings",
        "unit_salience",
        "summaries",
        "soul_records",
    ] {
        assert!(
            tables.contains(&name.to_string()),
            "`{name}` missing on open"
        );
    }
    assert_eq!(
        manifest_value(&store, "schema_version").as_deref(),
        Some("1")
    );
    assert!(
        get_embedding(&store, UnitKind::Lore, "lore-1")
            .expect("get after open")
            .is_some()
    );
}

// --- 2. write path (abort discards; checkpoint durable) ----------------------

#[test]
fn memory_writes_abort_or_checkpoint() {
    let tmp = TempStore::new("write-path");
    let store = tmp.create();

    // begin → put → abort: the row never existed outside the txn.
    store.begin().expect("begin");
    put_embedding(&store, UnitKind::Lore, "ephemeral", "h", &[1.0, 2.0]).expect("put");
    store.abort().expect("abort");
    assert!(
        get_embedding(&store, UnitKind::Lore, "ephemeral")
            .expect("get after abort")
            .is_none()
    );
    assert_eq!(count(&store, "unit_embeddings"), 0);

    // begin → put → checkpoint: durable across the barrier AND reopen.
    store.begin().expect("begin 2");
    put_embedding(&store, UnitKind::Summary, "pass-1#0", "h2", &[3.0, 4.0]).expect("put 2");
    store
        .checkpoint("pass-1", "memory barrier")
        .expect("checkpoint");
    assert!(
        get_embedding(&store, UnitKind::Summary, "pass-1#0")
            .expect("get after checkpoint")
            .is_some()
    );
    drop(store);
    let store = tmp.open();
    assert!(
        get_embedding(&store, UnitKind::Summary, "pass-1#0")
            .expect("get after reopen")
            .is_some()
    );
}

// --- 3. rewind (AC5: embeddings versioned WITH data) -------------------------

#[test]
fn memory_rows_rollback_with_rewind() {
    let tmp = TempStore::new("rewind");
    let store = tmp.create();

    // Ref A holds E1 + salience + a summary (staged txn, store.rs
    // rewind-test shape: begin before the first write so every
    // checkpoint commits an open txn).
    store.begin().expect("begin");
    put_embedding(&store, UnitKind::Lore, "e1", "h1", &[1.0, 0.0]).expect("put e1");
    set_salience(&store, UnitKind::Lore, "e1", 0.9, 1).expect("salience");
    create_summary(&store, &tier1_summary("pass-a#0", &["chron-1"])).expect("summary");
    let ref_a = store
        .checkpoint("pass-a", "baseline")
        .expect("checkpoint A");

    // Diverge: E2 + newer salience + another summary, anchored at ref B.
    put_embedding(&store, UnitKind::Lore, "e2", "h2", &[0.0, 1.0]).expect("put e2");
    set_salience(&store, UnitKind::Lore, "e1", 0.1, 9).expect("salience 2");
    create_summary(&store, &tier1_summary("pass-b#0", &["chron-2"])).expect("summary 2");
    let _ref_b = store.checkpoint("pass-b", "diverge").expect("checkpoint B");
    assert!(
        get_embedding(&store, UnitKind::Lore, "e2")
            .expect("get e2")
            .is_some()
    );

    // Rewind to A: E2 gone, E1 back, salience/summaries rolled back.
    store.abort().expect("close post-barrier txn");
    store.rewind(&ref_a.ref_name).expect("rewind");
    assert!(
        get_embedding(&store, UnitKind::Lore, "e1")
            .expect("get e1")
            .is_some()
    );
    assert!(
        get_embedding(&store, UnitKind::Lore, "e2")
            .expect("get e2 after rewind")
            .is_none()
    );
    let sal = get_salience(&store, UnitKind::Lore, "e1")
        .expect("salience")
        .expect("salience row");
    assert_eq!(sal.scored_day, 1, "salience rolled back to ref A state");
    assert_eq!(count(&store, "summaries"), 1);
    assert!(
        summary_sources(&store, "pass-b#0").is_err(),
        "summary rolled back"
    );
}

// --- 4. backfill idempotency (content-hash gate, §6.4:1236) ------------------

#[test]
fn backfill_gates_on_content_hash_and_replaces_in_place() {
    let tmp = TempStore::new("backfill");
    let store = tmp.create();

    // First write: hash H → unchanged(H) true (the pass skips it),
    // unchanged(other hash) false.
    put_embedding(&store, UnitKind::Lore, "lore-1", "H", &[1.0, 0.0]).expect("put H");
    assert!(embedding_unchanged(&store, UnitKind::Lore, "lore-1", "H").expect("unchanged"));
    assert!(!embedding_unchanged(&store, UnitKind::Lore, "lore-1", "OTHER").expect("changed"));
    assert!(!embedding_unchanged(&store, UnitKind::Lore, "absent", "H").expect("absent"));

    // Source text changed: re-embed (delete+insert) leaves exactly one
    // row per (kind,id) — no duplicates accumulate across passes.
    put_embedding(&store, UnitKind::Lore, "lore-1", "H2", &[0.0, 1.0]).expect("re-embed");
    assert_eq!(count(&store, "unit_embeddings"), 1);
    let row = get_embedding(&store, UnitKind::Lore, "lore-1")
        .expect("get")
        .expect("row present");
    assert_eq!(row.content_hash, "H2");
    assert_eq!(row.vector, vec![0.0, 1.0]);

    // Same content under a DIFFERENT unit id is fine (non-unique hash
    // index — distinct units may share content).
    put_embedding(&store, UnitKind::Lore, "lore-2", "H2", &[0.0, 1.0]).expect("put 2");
    assert_eq!(count(&store, "unit_embeddings"), 2);

    // list_embeddings: kind-scoped, ordered by unit_id (deterministic).
    let all = list_embeddings(&store, UnitKind::Lore).expect("list");
    assert_eq!(
        all.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        ["lore-1", "lore-2"]
    );
    assert!(
        list_embeddings(&store, UnitKind::Summary)
            .expect("list empty")
            .is_empty()
    );
}

// --- 5. dim contract (pin at first write; strict cell reads) ------------------

#[test]
fn dim_pins_at_first_write_and_refuses_mismatch() {
    let tmp = TempStore::new("dim");
    let store = tmp.create();

    // First write pins dim = 2.
    put_embedding(&store, UnitKind::Lore, "u1", "h", &[1.0, 2.0]).expect("pin");
    // Same dim, different unit: fine.
    put_embedding(&store, UnitKind::Summary, "u2", "h", &[3.0, 4.0]).expect("same dim");
    // Mismatched dim: named refusal, nothing written.
    let err = put_embedding(&store, UnitKind::Lore, "u3", "h", &[1.0, 2.0, 3.0])
        .expect_err("dim mismatch must refuse");
    assert!(
        matches!(
            err,
            MemoryError::DimMismatch {
                expected: 2,
                got: 3
            }
        ),
        "unexpected error: {err}"
    );
    assert_eq!(count(&store, "unit_embeddings"), 2);

    // Empty and non-finite write vectors refuse BEFORE the guard
    // (dim 0 is not an embedding; serde_json would write NaN as null).
    let err = put_embedding(&store, UnitKind::Lore, "u4", "h", &[]).expect_err("empty");
    assert!(
        matches!(err, MemoryError::BadEmbedding { .. }),
        "empty: {err}"
    );
    let err = put_embedding(&store, UnitKind::Lore, "u5", "h", &[f32::NAN, 1.0]).expect_err("nan");
    assert!(
        matches!(err, MemoryError::BadEmbedding { .. }),
        "nan: {err}"
    );
    let err = put_embedding(&store, UnitKind::Lore, "u6", "h", &[f32::INFINITY]).expect_err("inf");
    assert!(
        matches!(err, MemoryError::BadEmbedding { .. }),
        "inf: {err}"
    );
}

#[test]
fn corrupt_embedding_cells_refuse_loudly() {
    // Null entry (the serde_json NaN trap, hand-planted): BadEmbedding.
    let tmp = TempStore::new("corrupt-null");
    let store = tmp.create();
    store
        .query(
            "INSERT INTO unit_embeddings (unit_kind, unit_id, content_hash, dim, embedding) \
             VALUES ('lore', 'bad-null', 'h', 2, '[1.0, null]')",
            &[],
        )
        .expect("plant null cell");
    let err = get_embedding(&store, UnitKind::Lore, "bad-null").expect_err("null cell");
    assert!(
        matches!(err, MemoryError::BadEmbedding { .. }),
        "null: {err}"
    );
    drop(store);
    drop(tmp);

    // Wrong length vs the dim column: BadEmbedding.
    let tmp = TempStore::new("corrupt-len");
    let store = tmp.create();
    store
        .query(
            "INSERT INTO unit_embeddings (unit_kind, unit_id, content_hash, dim, embedding) \
             VALUES ('lore', 'bad-len', 'h', 2, '[1.0]')",
            &[],
        )
        .expect("plant short cell");
    let err = get_embedding(&store, UnitKind::Lore, "bad-len").expect_err("length cell");
    assert!(
        matches!(err, MemoryError::BadEmbedding { .. }),
        "len: {err}"
    );
    drop(store);
    drop(tmp);

    // Corrupt dim cell (0 — below the pin floor): BadDim.
    let tmp = TempStore::new("corrupt-dim");
    let store = tmp.create();
    store
        .query(
            "INSERT INTO unit_embeddings (unit_kind, unit_id, content_hash, dim, embedding) \
             VALUES ('lore', 'bad-dim', 'h', 0, '[1.0]')",
            &[],
        )
        .expect("plant dim cell");
    let err = get_embedding(&store, UnitKind::Lore, "bad-dim").expect_err("dim cell");
    assert!(matches!(err, MemoryError::BadDim { .. }), "dim: {err}");
    drop(store);
    drop(tmp);

    // The closed discriminator: `chat` is reserved (D1 deferral) and
    // refuses at parse until the vocabulary opens (D-1).
    assert_eq!(UnitKind::parse("lore"), Some(UnitKind::Lore));
    assert_eq!(UnitKind::parse("summary"), Some(UnitKind::Summary));
    assert_eq!(UnitKind::parse("chat"), None);
    assert_eq!(UnitKind::parse(""), None);
}

// --- 6. salience (side-table round-trip + hot-window filter) -----------------

#[test]
fn salience_roundtrip_and_hot_window_filter() {
    let tmp = TempStore::new("salience");
    let store = tmp.create();

    // Round-trip: score/scored_day come back exactly as written
    // (scored_day is pass-injected — no wall clock, D4).
    set_salience(&store, UnitKind::Lore, "u1", 0.9, 5).expect("set u1");
    set_salience(&store, UnitKind::Lore, "u2", 0.3, 6).expect("set u2");
    let u1 = get_salience(&store, UnitKind::Lore, "u1")
        .expect("get")
        .expect("u1");
    assert_eq!(
        u1,
        Salience {
            kind: UnitKind::Lore,
            id: "u1".to_string(),
            score: 0.9,
            scored_day: 5,
        }
    );
    assert!(
        get_salience(&store, UnitKind::Lore, "absent")
            .expect("absent")
            .is_none()
    );

    // Replace semantics (delete+insert): score moves, one row only.
    set_salience(&store, UnitKind::Lore, "u1", 0.5, 7).expect("replace");
    assert_eq!(count(&store, "unit_salience"), 2);
    assert_eq!(
        get_salience(&store, UnitKind::Lore, "u1")
            .expect("get")
            .expect("u1")
            .scored_day,
        7
    );

    // list_salience_at_least: inclusive lower bound, kind-isolated.
    let hot = list_salience_at_least(&store, UnitKind::Lore, 0.5).expect("list");
    assert_eq!(
        hot.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["u1"]
    );
    // (kind,id) PK: the same id under another kind is a separate row.
    set_salience(&store, UnitKind::Summary, "u1", 0.8, 7).expect("set summary u1");
    let hot = list_salience_at_least(&store, UnitKind::Summary, 0.0).expect("list 2");
    assert_eq!(hot.len(), 1);
    assert_eq!(hot[0].kind, UnitKind::Summary);
}

// --- 7. summaries (provenance drill-down + tier validation) -------------------

#[test]
fn summaries_round_trip_provenance_and_validate_tiers() {
    let tmp = TempStore::new("summaries");
    let store = tmp.create();

    // Derived `{pass_id}#{step_seq}` id (chronicle record-id pattern,
    // A3) round-trips with its source_ids intact (drill-down, AC6).
    create_summary(&store, &tier1_summary("pass-7#0", &["chron-1", "chron-2"])).expect("create");
    assert_eq!(
        summary_sources(&store, "pass-7#0").expect("sources"),
        vec!["chron-1".to_string(), "chron-2".to_string()]
    );
    let rows = get_summaries(&store, 1, None).expect("get tier 1");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].summary_id, "pass-7#0");
    assert_eq!(rows[0].scope, None);
    assert_eq!(rows[0].day, 3);

    // Tier-3 scene anchor: scope filter narrows, None lists all scopes.
    let mut scoped = tier1_summary("pass-7#3", &["pass-7#0"]);
    scoped.tier = 3;
    scoped.scope = Some("scene-x".to_string());
    create_summary(&store, &scoped).expect("create scoped");
    assert_eq!(
        get_summaries(&store, 3, Some("scene-x"))
            .expect("scoped")
            .len(),
        1
    );
    assert_eq!(
        get_summaries(&store, 3, Some("scene-y"))
            .expect("other")
            .len(),
        0
    );
    assert_eq!(
        get_summaries(&store, 3, None).expect("all tiers-3").len(),
        1
    );
    // Cross-tier listing (T6 scan surface) sees both.
    assert_eq!(list_summaries(&store, None, None).expect("all").len(), 2);
    assert_eq!(
        list_summaries(&store, Some(1), None).expect("tier 1").len(),
        1
    );

    // Unknown drill-down target: named refusal.
    let err = summary_sources(&store, "nope#0").expect_err("unknown");
    assert!(
        matches!(err, MemoryError::UnknownSummary { ref id } if id == "nope#0"),
        "unexpected: {err}"
    );

    // Tier validation: 0 = chronicle (no rows), ≥4 unset (§6.5).
    let mut bad = tier1_summary("pass-8#0", &[]);
    bad.tier = 0;
    let err = create_summary(&store, &bad).expect_err("tier 0");
    assert!(
        matches!(err, MemoryError::BadTier { tier: 0 }),
        "tier 0: {err}"
    );
    bad.tier = 4;
    let err = create_summary(&store, &bad).expect_err("tier 4");
    assert!(
        matches!(err, MemoryError::BadTier { tier: 4 }),
        "tier 4: {err}"
    );
    assert!(matches!(
        get_summaries(&store, 0, None).expect_err("get tier 0"),
        MemoryError::BadTier { .. }
    ));
    assert!(matches!(
        list_summaries(&store, Some(4), None).expect_err("list tier 4"),
        MemoryError::BadTier { .. }
    ));
    assert_eq!(count(&store, "summaries"), 2, "bad tiers wrote nothing");
}

/// Test-only pin of the derived `{pass_id}#{step_seq}` id grammar
/// (ruling A3: the id shape is caller-owned; the DAL only round-trips
/// whatever string it is given). Exactly one `#` separator, both
/// segments non-empty — nothing more is enforced at the store layer.
fn derived_summary_id_shape_ok(id: &str) -> bool {
    let mut parts = id.split('#');
    let (Some(pass_id), Some(step_seq), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !pass_id.is_empty() && !step_seq.is_empty()
}

#[test]
fn derived_summary_id_grammar_shape_pins_and_round_trips() {
    // Pin the validator itself: only the exact `{pass_id}#{step_seq}`
    // shape passes — no separator, extra separators, or empty segments
    // are all refused.
    assert!(derived_summary_id_shape_ok("pass-1#3"));
    assert!(derived_summary_id_shape_ok("campaign-0009#12"));
    assert!(!derived_summary_id_shape_ok("pass-1"), "no separator");
    assert!(!derived_summary_id_shape_ok("pass-1#2#3"), "two separators");
    assert!(!derived_summary_id_shape_ok("#3"), "empty pass segment");
    assert!(
        !derived_summary_id_shape_ok("pass-1#"),
        "empty step segment"
    );
    assert!(!derived_summary_id_shape_ok(""), "empty id");

    // The shared fixture helper produces conforming ids.
    assert!(derived_summary_id_shape_ok(
        &tier1_summary("pass-9#2", &["chron-1"]).summary_id
    ));

    // Round-trip: a well-formed derived id is stored and returned
    // verbatim — through both the tier listing and the drill-down
    // provenance path (AC6) — and still matches the shape contract.
    let tmp = TempStore::new("id-grammar");
    let store = tmp.create();
    let summary = tier1_summary("pass-9#2", &["chron-1", "chron-2"]);
    create_summary(&store, &summary).expect("create");
    let rows = get_summaries(&store, 1, None).expect("get");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].summary_id, "pass-9#2");
    assert!(derived_summary_id_shape_ok(&rows[0].summary_id));
    assert_eq!(
        summary_sources(&store, &rows[0].summary_id).expect("sources"),
        vec!["chron-1".to_string(), "chron-2".to_string()]
    );
    // Reopen: the id survives the barrier unchanged (shape stable).
    drop(store);
    let store = tmp.open();
    let rows = get_summaries(&store, 1, None).expect("get after open");
    assert_eq!(rows[0].summary_id, "pass-9#2");
    assert!(derived_summary_id_shape_ok(&rows[0].summary_id));
}

// --- 8. souls (upsert replaces; compression exemption marker) -----------------

#[test]
fn souls_upsert_replace_and_stay_out_of_summaries() {
    let tmp = TempStore::new("souls");
    let store = tmp.create();

    let soul = SoulRecord {
        char_id: "char-1".to_string(),
        content_hash: "h1".to_string(),
        payload: json!({"goals": ["find the relic"], "voice": "terse"}),
        updated_day: 2,
    };
    upsert_soul(&store, &soul).expect("upsert");
    let got = get_soul(&store, "char-1").expect("get").expect("soul row");
    assert_eq!(got.payload, soul.payload);
    assert_eq!(got.updated_day, 2);

    // Upsert replaces wholesale (delete+insert, D-7/OQ-5).
    let mut updated = soul.clone();
    updated.content_hash = "h2".to_string();
    updated.payload = json!({"goals": ["find the relic", "go home"]});
    updated.updated_day = 9;
    upsert_soul(&store, &updated).expect("upsert 2");
    assert_eq!(
        count(&store, "soul_records"),
        1,
        "upsert replaces, not stacks"
    );
    let got = get_soul(&store, "char-1")
        .expect("get 2")
        .expect("soul row 2");
    assert_eq!(got.payload, updated.payload);
    assert_eq!(got.content_hash, "h2");
    assert!(get_soul(&store, "char-absent").expect("absent").is_none());

    // Exemption marker (D-4): souls never enter summaries — the table
    // boundary IS the exemption; no tier transition can decay them.
    assert_eq!(count(&store, "summaries"), 0);
    assert!(list_summaries(&store, None, None).expect("list").is_empty());

    // Corrupt payload cell refuses with the named variant.
    let tmp2 = TempStore::new("souls-corrupt");
    let store2 = tmp2.create();
    store2
        .query(
            "INSERT INTO soul_records (char_id, content_hash, payload, updated_day) \
             VALUES ('char-bad', 'h', 'not-json', 1)",
            &[],
        )
        .expect("plant bad payload");
    let err = get_soul(&store2, "char-bad").expect_err("bad payload");
    assert!(
        matches!(err, MemoryError::BadSoulPayload { .. }),
        "unexpected: {err}"
    );
}

// --- 9. no side files (0009:105-106: single store file) ----------------------

#[test]
fn memory_writes_create_no_side_files() {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("st-memory-sidefiles-{}-{}", std::process::id(), n));
    fs::create_dir_all(&dir).expect("create dir");
    let path = dir.join("campaign.doltlite");
    let result = (|| -> Result<(), String> {
        let store = Store::create(&path).map_err(|e| e.to_string())?;
        store
            .checkpoint("pass-0", "baseline")
            .map_err(|e| e.to_string())?;
        let before = dir_listing(&dir);

        // One write to every §6.3 table, then a barrier.
        put_embedding(&store, UnitKind::Lore, "u1", "h", &[1.0, 0.0]).map_err(|e| e.to_string())?;
        set_salience(&store, UnitKind::Lore, "u1", 0.5, 1).map_err(|e| e.to_string())?;
        create_summary(&store, &tier1_summary("pass-1#0", &["chron-1"]))
            .map_err(|e| e.to_string())?;
        upsert_soul(
            &store,
            &SoulRecord {
                char_id: "char-1".to_string(),
                content_hash: "h".to_string(),
                payload: json!({}),
                updated_day: 1,
            },
        )
        .map_err(|e| e.to_string())?;
        store
            .checkpoint("pass-1", "memory writes")
            .map_err(|e| e.to_string())?;

        let after = dir_listing(&dir);
        if before != after {
            return Err(format!("side files appeared: {before:?} -> {after:?}"));
        }
        Ok(())
    })();
    // Cleanup runs even on failure so the temp dir never leaks.
    let _ = fs::remove_dir_all(&dir);
    assert!(
        result.is_ok(),
        "memory writes must not create side files: {:?}",
        result
    );
}

// --- 10. cosine_similarity (fixed corpus, D4/D-5) -----------------------------

#[test]
fn cosine_similarity_fixed_corpus() {
    // Identical direction: exactly 1.0.
    assert_eq!(cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]), 1.0);
    assert_eq!(cosine_similarity(&[2.0, 4.0], &[1.0, 2.0]), 1.0);
    // Orthogonal: exactly 0.0.
    assert_eq!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]), 0.0);
    // Opposite: -1.0.
    assert_eq!(cosine_similarity(&[1.0, 0.0], &[-1.0, 0.0]), -1.0);
    // Hand-computed third: a=[1,0], b=[1,1] → dot 1, |a| 1, |b| √2
    // → 1/√2 ≈ 0.7071067811865475 (f64 golden, deterministic).
    let golden = 1.0f64 / 2.0f64.sqrt();
    let got = cosine_similarity(&[1.0, 0.0], &[1.0, 1.0]);
    assert!((got - golden).abs() < 1e-12, "golden {golden}, got {got}");
    // Zero norm: no direction scores as no similarity (total fn).
    assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
    // Symmetry on the golden pair.
    assert_eq!(
        cosine_similarity(&[1.0, 1.0], &[1.0, 0.0]),
        cosine_similarity(&[1.0, 0.0], &[1.0, 1.0])
    );
}

#[test]
#[should_panic(expected = "dim mismatch")]
fn cosine_similarity_panics_on_length_mismatch() {
    // Caller bug by contract (store-pinned dim makes mismatches
    // impossible from stored data) — deliberate deterministic panic.
    let _ = cosine_similarity(&[1.0, 0.0], &[1.0, 0.0, 0.0]);
}
