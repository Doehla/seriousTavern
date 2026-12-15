//! T4/T5 integration suite: chronicle append/query/history, effect round-trip
//! through the flow runner, replay determinism, the failed-pass zero-row
//! guarantee, and rebuild-from-checkpoint equality (§1.5, §4 identity);
//! plus the visibility layer (audience filtering, §1.6).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use serious_tavern::chronicle::{
    self, ChronicleError, ChronicleRecord, Provenance, RecordFilter, Visibility,
};
use serious_tavern::flow::{self, Effect, FlowError, Outcome, Pass, Stage};
use serious_tavern::store::executor::DoltStoreExecutor;
use serious_tavern::store::{Store, StoreWrite, WriteOp};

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
            "st-chron-{}-{}-{}.doltlite",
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
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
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

/// A grammar-valid chronicle record fixture (OQ-6: strict visibility /
/// provenance enums, §1.2-grammar scope/type).
fn rec(pass_id: &str, step_seq: usize, day: i64, scope: &str, rtype: &str) -> ChronicleRecord {
    ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day,
        scope: scope.to_string(),
        rtype: rtype.to_string(),
        payload: json!({ "note": format!("{pass_id}/{step_seq}") }),
        visibility: Visibility::Player,
        provenance: Provenance::Simulated,
    }
}

fn ids(records: &[ChronicleRecord]) -> Vec<(String, usize)> {
    records
        .iter()
        .map(|r| (r.pass_id.clone(), r.step_seq))
        .collect()
}

#[test]
fn append_then_query_by_day_scope_type() {
    let tmp = TempStore::new("query");
    let store = tmp.create();

    let records = [
        rec("pass-a", 0, 1, "town", "greet"),
        rec("pass-a", 1, 1, "town", "part"),
        rec("pass-b", 0, 2, "town", "greet"),
        rec("pass-b", 1, 2, "forest", "greet"),
    ];
    for record in &records {
        chronicle::append(&store, record).expect("append");
    }

    // The (day, scope, type) index exists (OQ-2: bootstrap DDL + open).
    let idx = store
        .query(
            "SELECT name FROM sqlite_master WHERE type = 'index' \
             AND name = 'chronicle_day_scope_type'",
            &[],
        )
        .expect("index probe");
    assert_eq!(idx.len(), 1, "chronicle index must exist");

    // Unfiltered recall is ordered by (day, pass_id, step_seq).
    let all = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: None,
            scope: None,
            rtype: None,
            visibility: None,
        },
        None,
    )
    .expect("query all");
    assert_eq!(
        ids(&all),
        vec![
            ("pass-a".to_string(), 0),
            ("pass-a".to_string(), 1),
            ("pass-b".to_string(), 0),
            ("pass-b".to_string(), 1),
        ]
    );

    // Filter fields AND together.
    let day1 = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: Some(1),
            scope: None,
            rtype: None,
            visibility: None,
        },
        None,
    )
    .expect("query day");
    assert_eq!(day1.len(), 2);
    let town = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: None,
            scope: Some("town".to_string()),
            rtype: None,
            visibility: None,
        },
        None,
    )
    .expect("query scope");
    assert_eq!(town.len(), 3);
    let combo = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: Some(1),
            scope: Some("town".to_string()),
            rtype: Some("greet".to_string()),
            visibility: None,
        },
        None,
    )
    .expect("query combo");
    assert_eq!(ids(&combo), vec![("pass-a".to_string(), 0)]);

    // Limit caps recall.
    let capped = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: None,
            scope: None,
            rtype: None,
            visibility: None,
        },
        Some(2),
    )
    .expect("query limited");
    assert_eq!(capped.len(), 2);

    // History walks in PK order; from_pass yields strictly-later rows.
    let trail = chronicle::history(&store, None, None).expect("history");
    assert_eq!(ids(&trail), ids(&all));
    let after = chronicle::history(&store, Some(("pass-a", 0)), None).expect("history after");
    assert_eq!(
        ids(&after),
        vec![
            ("pass-a".to_string(), 1),
            ("pass-b".to_string(), 0),
            ("pass-b".to_string(), 1),
        ]
    );
}

/// Stage emitting one chronicle append as an effect (OQ-3: appends are
/// `Effect::StoreWrite`; atomicity inherited from the pass transaction).
fn stage_emit(_: &()) -> Result<((), Vec<Effect>), FlowError> {
    let record = rec("pass-e", 0, 1, "town", "greet");
    match chronicle::append_effect(&record) {
        Ok(effect) => Ok(((), vec![effect])),
        Err(e) => Err(FlowError::StageFailed {
            step: "emit",
            message: e.to_string(),
        }),
    }
}

#[test]
fn append_effect_roundtrip_through_executor() {
    let tmp = TempStore::new("effect");
    let store = tmp.create();
    let pass = Pass {
        name: "t4-effect",
        stages: vec![Stage {
            name: "emit",
            run: stage_emit,
        }],
    };
    let mut executor = DoltStoreExecutor::new(&store);
    let outcome = flow::run(&pass, "pass-e", (), &mut executor);
    assert!(matches!(outcome, Outcome::Success { .. }));

    // The caller drives the barrier: the staged append lands there.
    store.checkpoint("pass-e", "barrier").expect("checkpoint");
    let rows = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: None,
            scope: None,
            rtype: None,
            visibility: None,
        },
        None,
    )
    .expect("query");
    assert_eq!(ids(&rows), vec![("pass-e".to_string(), 0)]);
    assert_eq!(rows[0].visibility, Visibility::Player);
    assert_eq!(rows[0].provenance, Provenance::Simulated);

    // An invalid record fails validation BEFORE any effect is produced.
    let bad = ChronicleRecord {
        scope: "Bad Scope".to_string(),
        ..rec("pass-e", 1, 1, "town", "greet")
    };
    assert!(matches!(
        chronicle::append_effect(&bad),
        Err(ChronicleError::InvalidScope { .. })
    ));
    let bad_type = ChronicleRecord {
        rtype: "Nope!".to_string(),
        ..rec("pass-e", 1, 1, "town", "greet")
    };
    assert!(matches!(
        chronicle::append_effect(&bad_type),
        Err(ChronicleError::InvalidType { .. })
    ));
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"),
        1,
        "invalid records must not reach the store"
    );
}

#[test]
fn rtype_grammar_admits_one_dot_and_refuses_garbage() {
    // 0008-T2-R1 ruling: the rtype grammar was over-applying the §1.2
    // entity-id word-segment grammar to a field §1.5 governs separately
    // (§1.5 L219-220: "event kind, extensible by registration"; §5.2
    // L857-858 mandates the registered dotted type `thread.progress`).
    // The relaxed grammar admits a bare word segment OR exactly one dot
    // separating two word segments. The scope field gained a SEPARATE,
    // later relaxation (0010-T7-A12: word segment OR §1.2 entity id —
    // `scope.*` scope-instance ids must be representable per §1.5/§3.3).
    let tmp = TempStore::new("rtype-grammar");
    let store = tmp.create();
    // Accepted: bare word segments (previously-valid — additive, zero
    // removals) AND the dotted shape (word.word).
    for (step_seq, good) in [(0, "greet"), (1, "thread.progress"), (2, "a.b")] {
        chronicle::append(&store, &rec("pass-r", step_seq, 1, "town", good))
            .expect("valid rtype appends");
    }
    // Refused garbage: uppercase, double dot, leading/trailing dot,
    // empty segment, dot-in-slug, three segments — all named
    // InvalidType.
    for bad in [
        "Nope!",
        "Thread",
        "a..b",
        ".a",
        "a.",
        "",
        "a.-b",
        "a.b.c",
        "thread.progress.x",
    ] {
        let record = rec("pass-r", 9, 1, "town", bad);
        assert!(
            matches!(
                chronicle::append(&store, &record),
                Err(ChronicleError::InvalidType { .. })
            ),
            "rtype {bad:?} must refuse as InvalidType"
        );
    }
    // 0010-T7-A12: the scope field now accepts §1.2 entity ids too —
    // `scope.*` scope-instance ids (§1.5/§3.3) are representable again.
    // Additive: bare word segments keep working; garbage still refuses.
    let dotted_scope = ChronicleRecord {
        scope: "scope.region.theland".to_string(),
        ..rec("pass-r", 10, 1, "town", "greet")
    };
    chronicle::append(&store, &dotted_scope)
        .expect("dotted scope-instance ids are valid (0010-T7-A12)");
    let bad_scope = ChronicleRecord {
        scope: "Bad Scope".to_string(),
        ..rec("pass-r", 11, 1, "town", "greet")
    };
    assert!(matches!(
        chronicle::append(&store, &bad_scope),
        Err(ChronicleError::InvalidScope { .. })
    ));
    // The four valid appends landed (working view).
    let rows = store
        .query("SELECT COUNT(*) FROM chronicle", &[])
        .expect("count");
    assert_eq!(
        rows.first().and_then(|r| r.get(0)).and_then(|v| v.as_i64()),
        Some(4),
        "only valid appends land"
    );
}

/// The shared fixture sequence for determinism/replay tests.
fn fixture_sequence() -> Vec<ChronicleRecord> {
    vec![
        rec("pass-a", 0, 1, "town", "greet"),
        rec("pass-a", 1, 1, "town", "part"),
        rec("pass-b", 0, 2, "town", "greet"),
    ]
}

#[test]
fn replay_determinism_same_events_same_content_hash() {
    // §4 identity: two independent stores fed the identical event sequence
    // must produce the same table content hash — replay is deterministic.
    let tmp_a = TempStore::new("replay-a");
    let tmp_b = TempStore::new("replay-b");
    let store_a = tmp_a.create();
    let store_b = tmp_b.create();
    for record in fixture_sequence() {
        chronicle::append(&store_a, &record).expect("append a");
        chronicle::append(&store_b, &record).expect("append b");
    }
    store_a.checkpoint("pass-b", "cp").expect("checkpoint a");
    store_b.checkpoint("pass-b", "cp").expect("checkpoint b");
    let hash_a = store_a
        .table_content_hash("chronicle", "HEAD")
        .expect("hash a");
    let hash_b = store_b
        .table_content_hash("chronicle", "HEAD")
        .expect("hash b");
    assert_eq!(hash_a, hash_b, "identical events must replay identically");
}

#[test]
fn replay_after_rewind_equals_forward() {
    // Forward run: r1, r2 committed under pass-a, then r3 appended.
    let tmp = TempStore::new("rewind-eq");
    let store = tmp.create();
    let seq = fixture_sequence();
    chronicle::append(&store, &seq[0]).expect("append r1");
    chronicle::append(&store, &seq[1]).expect("append r2");
    let cp = store.checkpoint("pass-a", "mid").expect("checkpoint mid");
    chronicle::append(&store, &seq[2]).expect("append r3");
    // Land r3 behind a barrier so the forward identity is the committed
    // state (appends alone are SQL-level; dolt commits happen at barriers).
    store
        .checkpoint("pass-b", "forward")
        .expect("checkpoint forward");
    let forward_hash = store
        .table_content_hash("chronicle", "HEAD")
        .expect("forward hash");

    // Snapshot the divergent tail BEFORE the rewind (§5.4 step 1), then
    // rebuild from the checkpoint: the result must equal the forward run.
    let divergent = chronicle::divergent_range(&store, &cp).expect("divergent");
    assert_eq!(ids(&divergent), vec![("pass-b".to_string(), 0)]);
    let report = chronicle::rebuild(&store, &cp, divergent).expect("rebuild");
    assert_eq!(report.divergent_count, 1);
    assert_eq!(
        report.content_hash, forward_hash,
        "rebuild must reproduce the forward-run identity"
    );
}

/// Stage that always fails after the chronicle append was staged.
fn stage_boom(_: &()) -> Result<((), Vec<Effect>), FlowError> {
    Err(FlowError::StageFailed {
        step: "boom",
        message: "deliberate test failure".to_string(),
    })
}

#[test]
fn failed_pass_leaves_zero_chronicle_rows() {
    // §1.5: a failed pass never commits — no rollback surgery needed.
    let tmp = TempStore::new("fail-zero");
    let store = tmp.create();
    let pass = Pass {
        name: "t4-fail",
        stages: vec![
            Stage {
                name: "emit",
                run: stage_emit,
            },
            Stage {
                name: "boom",
                run: stage_boom,
            },
        ],
    };
    let mut executor = DoltStoreExecutor::new(&store);
    let outcome = flow::run(&pass, "pass-f", (), &mut executor);
    match &outcome {
        Outcome::Failed(failure) => {
            assert_eq!(failure.step, "boom");
            assert_eq!(failure.step_seq, 1);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"),
        0,
        "the failed pass must never commit its staged append"
    );

    // Recovery replays (and fails again deterministically); the store must
    // still hold zero rows for the failed pass afterwards.
    let recovered = flow::recover(&pass, outcome, &mut executor);
    match &recovered {
        Outcome::Failed(failure) => assert_eq!(failure.step, "boom"),
        other => panic!("expected Failed after replay, got {other:?}"),
    }
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"),
        0,
        "recovery must not resurrect the failed pass's rows"
    );
}

#[test]
fn rebuild_from_checkpoint_equals_full_replay() {
    // Forward reference store: the full P1..P5 sequence committed.
    let tmp_f = TempStore::new("rebuild-ref");
    let store_f = tmp_f.create();
    let tail = vec![
        rec("pass-b", 0, 2, "town", "greet"),
        rec("pass-b", 1, 2, "town", "part"),
        rec("pass-b", 2, 3, "forest", "greet"),
    ];
    for record in [
        rec("pass-a", 0, 1, "town", "greet"),
        rec("pass-a", 1, 1, "town", "part"),
    ]
    .into_iter()
    .chain(tail.iter().cloned())
    {
        chronicle::append(&store_f, &record).expect("append ref");
    }
    store_f
        .checkpoint("pass-b", "full")
        .expect("checkpoint ref");
    let full_hash = store_f
        .table_content_hash("chronicle", "HEAD")
        .expect("full hash");

    // Working store: checkpoint after P2, diverge with P3..P5, then rebuild
    // from the divergent snapshot — must equal the full forward replay.
    let tmp = TempStore::new("rebuild");
    let store = tmp.create();
    chronicle::append(&store, &rec("pass-a", 0, 1, "town", "greet")).expect("append p1");
    chronicle::append(&store, &rec("pass-a", 1, 1, "town", "part")).expect("append p2");
    let cp = store.checkpoint("pass-a", "mid").expect("checkpoint mid");
    for record in &tail {
        chronicle::append(&store, record).expect("append divergent");
    }

    let divergent = chronicle::divergent_range(&store, &cp).expect("divergent");
    assert_eq!(
        ids(&divergent),
        vec![
            ("pass-b".to_string(), 0),
            ("pass-b".to_string(), 1),
            ("pass-b".to_string(), 2),
        ],
        "divergent range must be the ordered tail after the checkpoint"
    );
    let report = chronicle::rebuild(&store, &cp, divergent).expect("rebuild");
    assert_eq!(report.divergent_count, 3);
    assert_eq!(
        report.content_hash, full_hash,
        "rebuild from checkpoint must equal full replay for the covered range"
    );
}

#[test]
fn duplicate_id_is_rejected() {
    // OQ-5: the derived id is a PK; a second append of the same
    // (pass_id, step_seq) is a caller bug and must hard-error.
    let tmp = TempStore::new("dup");
    let store = tmp.create();
    let record = rec("pass-d", 0, 1, "town", "greet");
    chronicle::append(&store, &record).expect("first append");
    assert!(matches!(
        chronicle::append(&store, &record),
        Err(ChronicleError::DuplicateId { .. })
    ));
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"),
        1,
        "the duplicate must not land"
    );
}

#[test]
fn rebuild_rejects_duplicate_ids_in_batch() {
    // MINOR-1 regression: a same-batch id collision must fail the
    // pre-check BEFORE the rewind — no half-replayed state, no leaked
    // transaction, committed rows untouched.
    let tmp = TempStore::new("rebuild-dup");
    let store = tmp.create();
    chronicle::append(&store, &rec("pass-a", 0, 1, "town", "greet")).expect("append");
    let cp = store.checkpoint("pass-a", "mid").expect("checkpoint");
    let dup_batch = vec![
        rec("pass-b", 0, 2, "town", "greet"),
        rec("pass-b", 0, 2, "town", "greet"),
    ];
    assert!(matches!(
        chronicle::rebuild(&store, &cp, dup_batch),
        Err(ChronicleError::DuplicateId { .. })
    ));
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"),
        1,
        "committed state must survive the rejected rebuild"
    );
}

// --- T5: visibility layer (§1.6) -------------------------------------------------

/// Audience-ceiling filtering: player audience sees player-facing records
/// only; GM audience sees everything; unfiltered recall is unchanged; and
/// the hidden row stays PRESENT in the table (§1.1 nothing secret by
/// omission — the layer filters, it never deletes).
#[test]
fn player_audience_excludes_gm_records_gm_audience_sees_all() {
    let tmp = TempStore::new("t5-audience");
    let store = tmp.create();
    let mut gm = rec("pass-a", 0, 1, "town", "secret");
    gm.visibility = Visibility::Gm;
    let player = rec("pass-a", 1, 1, "town", "greet");
    chronicle::append(&store, &gm).expect("append gm");
    chronicle::append(&store, &player).expect("append player");

    let to_player = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: None,
            scope: None,
            rtype: None,
            visibility: Some(Visibility::Player),
        },
        None,
    )
    .expect("player query");
    assert_eq!(ids(&to_player), vec![("pass-a".to_string(), 1)]);

    let to_gm = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: None,
            scope: None,
            rtype: None,
            visibility: Some(Visibility::Gm),
        },
        None,
    )
    .expect("gm query");
    assert_eq!(
        ids(&to_gm),
        vec![("pass-a".to_string(), 0), ("pass-a".to_string(), 1)]
    );

    // No audience filter = whole table (pre-T5 behavior unchanged).
    let unfiltered = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: None,
            scope: None,
            rtype: None,
            visibility: None,
        },
        None,
    )
    .expect("unfiltered query");
    assert_eq!(unfiltered.len(), 2);

    // Nothing secret by omission: the GM row is still physically present.
    store
        .checkpoint("pass-a", "t5 barrier")
        .expect("checkpoint");
    assert_eq!(
        raw_count(tmp.path(), "SELECT COUNT(*) FROM chronicle"),
        2,
        "hidden content is present and tagged, never absent (§1.1)"
    );
}

/// Every visibility variant survives an append → query round-trip through
/// the store (TEXT forms pinned by the chronicle unit test).
#[test]
fn visibility_tags_round_trip_through_store() {
    let tmp = TempStore::new("t5-roundtrip");
    let store = tmp.create();
    for (step_seq, vis) in [(0usize, Visibility::Gm), (1, Visibility::Player)] {
        let mut r = rec("pass-rt", step_seq, 1, "town", "tagged");
        r.visibility = vis;
        chronicle::append(&store, &r).expect("append");
    }
    let rows = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: None,
            scope: None,
            rtype: None,
            visibility: None,
        },
        None,
    )
    .expect("query");
    assert_eq!(rows.len(), 2);
    for r in &rows {
        let expected = if r.step_seq == 0 {
            Visibility::Gm
        } else {
            Visibility::Player
        };
        assert_eq!(r.visibility, expected, "tag must round-trip exactly");
    }
}

/// The single predicate (`visible_to_audience`, T5 OQ-3) must agree with
/// the SQL audience filter on the same data — one source of truth for
/// future report/derived-state consumers (§1.6, §5, §7.1).
#[test]
fn predicate_matches_query_filter() {
    // Pure 2×2 truth table: a record is visible to an audience iff it is
    // at least as public as the audience (Gm < Player restriction order).
    for tag in [Visibility::Gm, Visibility::Player] {
        for audience in [Visibility::Gm, Visibility::Player] {
            assert_eq!(
                tag.visible_to_audience(audience),
                tag >= audience,
                "predicate must mirror the derived restriction order"
            );
        }
    }
    assert!(Visibility::Gm.visible_to_audience(Visibility::Gm));
    assert!(!Visibility::Gm.visible_to_audience(Visibility::Player));
    assert!(Visibility::Player.visible_to_audience(Visibility::Gm));
    assert!(Visibility::Player.visible_to_audience(Visibility::Player));

    // Store agreement: query results equal the predicate-filtered set.
    let tmp = TempStore::new("t5-predicate");
    let store = tmp.create();
    let mut gm = rec("pass-p", 0, 1, "town", "x");
    gm.visibility = Visibility::Gm;
    chronicle::append(&store, &gm).expect("append gm");
    chronicle::append(&store, &rec("pass-p", 1, 1, "town", "x")).expect("append player");
    let all = chronicle::query(
        &store,
        &RecordFilter {
            day_range: None,
            day: None,
            scope: None,
            rtype: None,
            visibility: None,
        },
        None,
    )
    .expect("query all");
    for audience in [Visibility::Gm, Visibility::Player] {
        let rows = chronicle::query(
            &store,
            &RecordFilter {
                day_range: None,
                day: None,
                scope: None,
                rtype: None,
                visibility: Some(audience),
            },
            None,
        )
        .expect("audience query");
        let expected: Vec<(String, usize)> = all
            .iter()
            .filter(|r| r.visibility.visible_to_audience(audience))
            .map(|r| (r.pass_id.clone(), r.step_seq))
            .collect();
        assert_eq!(
            ids(&rows),
            expected,
            "SQL filter must match the Rust predicate for {audience:?}"
        );
    }
}

/// MINOR-1 regression (T5 review): OQ-6 strictness lives on the READ
/// path. A row whose visibility TEXT is unknown — written behind the
/// enum, e.g. by a future migration or a hand-edited store — must be a
/// hard error on recall, never silently dropped. The shared `parse` is
/// Option-only; chronicle maps `None` → `InvalidVisibility`.
#[test]
fn unknown_visibility_text_is_a_strict_read_error() {
    let tmp = TempStore::new("t5-strict");
    let store = tmp.create();
    // Raw insert bypassing chronicle::append validation (the only way to
    // get an out-of-enum tag past the writer).
    store
        .apply_write(&StoreWrite {
            table: "chronicle".to_string(),
            op: WriteOp::Insert,
            row: json!({
                "id": "pass-x#0",
                "pass_id": "pass-x",
                "step_seq": 0,
                "day": 1,
                "scope": "town",
                "type": "greet",
                "payload": "{}",
                "visibility": "bogus",
                "provenance": "observed",
            }),
        })
        .expect("raw insert");
    assert!(matches!(
        chronicle::query(
            &store,
            &RecordFilter {
                day_range: None,
                day: None,
                scope: None,
                rtype: None,
                visibility: None,
            },
            None,
        ),
        Err(ChronicleError::InvalidVisibility { .. })
    ));
}
