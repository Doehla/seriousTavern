//! Integration tests for the §6.4 recall pipeline (task 0009-T5).
//!
//! Pins the brief's test plan: (1) fixed named stage shape returning
//! (context, effects); (2) hot-window never full-scans — structural
//! day_range pin + query-surface + provenance bounds; (3) backfill
//! idempotency by content hash; (4) ranking total order (score desc,
//! tie-break (kind, id) asc) over fixed vectors; (5) salience
//! recompute determinism (stored == recompute, AC5; neutral seams A4);
//! plus the compression-check noop wiring (A3/D-5) and the embedding
//! write-path content-hash gate (D-7). Deterministic: fixed inputs,
//! FakeTransport canned vectors, pass-injected days — no network or
//! wall clock (D4).

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::campaign::sha256_hex;
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter, Visibility};
use serious_tavern::flow::FlowError;
use serious_tavern::llm::{
    EnvFn, FakeTransport, GenParams, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::memory::{
    SummaryRecord, UnitKind, cosine_similarity, create_summary, ensure_tables, get_embedding,
    get_salience, put_embedding,
};
use serious_tavern::recall::{
    BackfillReport, Bucket, CANON_BOOST, CompressionCheck, CompressionRequest, EmbedUnit,
    PLAYER_ATTENTION_BOOST, RECENCY_DECAY_PER_DAY, RECENT_DAY_WINDOW, RELATIONSHIP_BONUS,
    RankedItem, RecallContext, RecallError, SALIENCE_BASE, SALIENT_ANCHOR_THRESHOLD,
    SalienceFactors, UnitRef, backfill, bucketing_stage, compression_check_noop,
    compression_check_stage, hot_window_filter, plan_embedding_writes, rank, rank_stage,
    recall_pass, recompute_salience, retrieval_stage, salience_for, salience_stage, score_salience,
};
use serious_tavern::store::Store;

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
            "st-recall-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        TempStore { path }
    }

    fn create(&self) -> Store {
        let store = Store::create(&self.path).expect("Store::create");
        ensure_tables(&store).expect("ensure_tables");
        store
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Grammar-valid chronicle record fixture (arcs.rs precedent).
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

// --- LLM client fixture (llm_client.rs pattern; zero network) ----------------

fn env_from(vars: &[(&'static str, &'static str)]) -> EnvFn {
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    Arc::new(move |name: &str| {
        vars.iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .ok_or(std::env::VarError::NotPresent)
    })
}

fn prof(base: &str, model: &str) -> Profile {
    Profile {
        base_url: base.to_string(),
        model: model.to_string(),
        format: WireFormat::Chat,
        api_key_env: None,
        source: None,
        fallback: Vec::new(),
        params: Some(GenParams {
            temperature: Some(0.5),
            max_tokens: Some(100),
            top_p: None,
            stop: None,
        }),
    }
}

/// Client wired to a canned-response transport, embedding role mapped.
fn emb_client(responses: Vec<Value>) -> (LlmClient, Arc<FakeTransport>) {
    let transport = Arc::new(FakeTransport::new(responses));
    let mut config = LlmConfig::default();
    config
        .profiles
        .insert("e".to_string(), prof("http://x/v1", "emb"));
    config.roles.insert(Role::Embedding, "e".to_string());
    let client = LlmClient::with_env(
        env_from(&[]),
        Arc::new(Registry::new(config).expect("reg")),
        transport.clone(),
    );
    (client, transport)
}

// --- 1. pure-stage shape (pin 1) ----------------------------------------------

#[test]
fn recall_pass_stage_shape_is_fixed_and_pure() {
    let tmp = TempStore::new("stage-shape");
    let store = tmp.create();
    let pass = recall_pass();
    assert_eq!(pass.name, "recall");
    // Stage order FIXED (§6.4:1227-1231): salience → bucketing →
    // compression check → retrieval → rank; step_seq = index.
    let names: Vec<&str> = pass.stages.iter().map(|s| s.name).collect();
    assert_eq!(
        names,
        [
            "salience",
            "bucketing",
            "compression_check",
            "retrieval",
            "rank"
        ]
    );
    // Every stage is a named Stage whose run matches StageFn and
    // returns (context, effects) — on an empty store all five run.
    let mut ctx = RecallContext::new(&store, "p1", 10);
    assert!(ctx.compression_request.is_none());
    for stage in &pass.stages {
        let (next, effects) = (stage.run)(&ctx).expect("stage runs on empty store");
        assert!(effects.is_empty(), "stage {} emitted effects", stage.name);
        ctx = next;
    }
    assert!(ctx.ranked.is_empty());
    // The default compression hook is the noop → None (A3/D-5).
    assert!(ctx.compression_request.is_none());
    assert!(matches!(compression_check_noop(&ctx), Ok(None)));
}

// --- 2. hot window never full-scans (pin 2) -----------------------------------

#[test]
fn hot_window_always_carries_day_range_and_bounds_retrieval() {
    // (a) STRUCTURAL pin: hot_window_filter ALWAYS emits day_range —
    // the no-full-scan guarantee (D-6; test 2). Any day, any scope.
    for day in [0, 1, 7, 1000] {
        let f = hot_window_filter(day, None);
        assert_eq!(f.day_range, Some((day - RECENT_DAY_WINDOW + 1, day)));
        assert_eq!(f.day, None);
        let f2 = hot_window_filter(day, Some("castle"));
        assert_eq!(f2.day_range, Some((day - RECENT_DAY_WINDOW + 1, day)));
        assert_eq!(f2.scope.as_deref(), Some("castle"));
    }

    let tmp = TempStore::new("hot-window");
    let store = tmp.create();
    // (b) QUERY SURFACE: a multi-day corpus (days 1,2,3,8,9,10,20);
    // the window filter over day 10 sees only days 8-10 (window 4..10).
    let corpus = [
        ("hp", 0, 1),
        ("hp", 1, 2),
        ("hp", 2, 3),
        ("hp", 3, 8),
        ("hp", 4, 9),
        ("hp", 5, 10),
        ("hp", 6, 20),
    ];
    for (pass, step, day) in corpus {
        chronicle::append(&store, &rec(pass, step, day, "castle", "event")).expect("append");
    }
    let whole = chronicle::query(&store, &RecordFilter::default(), None).expect("query");
    assert_eq!(whole.len(), 7, "corpus seeded");
    let rows = chronicle::query(&store, &hot_window_filter(10, None), None).expect("query");
    let days: Vec<i64> = rows.iter().map(|r| r.day).collect();
    assert_eq!(days, [8, 9, 10], "window bounds the recall surface");

    // (c) RETRIEVAL provenance: a scoped summary rides hot-window
    // records as `{pass_id}#{step_seq}` — in-window only.
    let content = "the siege of castle";
    create_summary(
        &store,
        &SummaryRecord {
            summary_id: "s1".to_string(),
            tier: 1,
            scope: Some("castle".to_string()),
            content: content.to_string(),
            content_hash: sha256_hex(content.as_bytes()),
            source_ids: vec![],
            day: 10,
        },
    )
    .expect("create_summary");
    put_embedding(
        &store,
        UnitKind::Summary,
        "s1",
        &sha256_hex(content.as_bytes()),
        &[0.5, 0.5],
    )
    .expect("put_embedding");

    let mut ctx = RecallContext::new(&store, "rp", 10);
    ctx.current_scope = Some("castle".to_string());
    let (c, _) = salience_stage(&ctx).expect("salience stage");
    ctx = c;
    let (c, _) = bucketing_stage(&ctx).expect("bucketing stage");
    ctx = c;
    let (c, _) = compression_check_stage(&ctx).expect("compression stage");
    ctx = c;
    let (c, _) = retrieval_stage(&ctx).expect("retrieval stage");
    ctx = c;
    let (c, _) = rank_stage(&ctx).expect("rank stage");
    ctx = c;
    assert_eq!(ctx.ranked.len(), 1, "one ranked item");
    let item = &ctx.ranked[0];
    assert_eq!(
        item.unit,
        UnitRef {
            kind: UnitKind::Summary,
            id: "s1".to_string()
        }
    );
    assert_eq!(item.bucket, Bucket::Episodic);
    for id in ["hp#3", "hp#4", "hp#5"] {
        assert!(item.provenance.iter().any(|p| p == id), "missing {id}");
    }
    for id in ["hp#0", "hp#6"] {
        assert!(
            !item.provenance.iter().any(|p| p == id),
            "out-of-window {id} leaked"
        );
    }

    // (d) DANGLING exact-ID reference ⇒ named refusal, never a silent
    // drop (D-4): fixed_lore id with no embedding row errors by name.
    let mut ctx2 = RecallContext::new(&store, "rp2", 10);
    ctx2.fixed_lore_ids = vec!["ghost".to_string()];
    let (c, _) = bucketing_stage(&ctx2).expect("bucketing stage");
    ctx2 = c;
    match retrieval_stage(&ctx2) {
        Err(FlowError::StageFailed { step, message }) => {
            assert_eq!(step, "retrieval");
            assert!(
                message.contains("missing embedding for lore `ghost`"),
                "named dangling refusal, got: {message}"
            );
        }
        _ => panic!("dangling fixed-lore id must refuse by name"),
    }
}

// --- 3. backfill idempotency (pin 3) -------------------------------------------

#[tokio::test]
async fn backfill_is_idempotent_by_content_hash() {
    let tmp = TempStore::new("backfill");
    let store = tmp.create();
    // Fixed 2-vector corpus; one canned response per unit (transport
    // pops the queue — exhausted only if a second run embeds, which
    // idempotency forbids).
    let (client, _transport) = emb_client(vec![
        json!({"data": [{"embedding": [0.5, 0.25]}]}),
        json!({"data": [{"embedding": [0.25, 0.5]}]}),
    ]);
    let units = vec![
        EmbedUnit {
            kind: UnitKind::Lore,
            id: "l1",
            text: "alpha",
        },
        EmbedUnit {
            kind: UnitKind::Summary,
            id: "s1",
            text: "beta",
        },
    ];
    let first = backfill(&store, &client, &units, 10)
        .await
        .expect("backfill 1");
    assert_eq!(
        first,
        BackfillReport {
            embedded: 2,
            skipped: 0,
            salience_updated: 2
        }
    );
    let e1 = get_embedding(&store, UnitKind::Lore, "l1")
        .expect("get")
        .expect("row");
    assert_eq!(e1.content_hash, sha256_hex(b"alpha"));
    assert_eq!(e1.vector, vec![0.5, 0.25]);
    // Salience recomputed for touched units (D-3/D-8).
    let sal = get_salience(&store, UnitKind::Lore, "l1")
        .expect("get")
        .expect("row");
    assert!(sal.score > 0.0);

    // Second run: every unit unchanged ⇒ 0 embedded, rows identical.
    let second = backfill(&store, &client, &units, 10)
        .await
        .expect("backfill 2");
    assert_eq!(
        second,
        BackfillReport {
            embedded: 0,
            skipped: 2,
            salience_updated: 0
        }
    );
    let e1b = get_embedding(&store, UnitKind::Lore, "l1")
        .expect("get")
        .expect("row");
    assert_eq!(e1b.content_hash, e1.content_hash);
    assert_eq!(e1b.vector, e1.vector);
    // The write-path plan agrees: nothing left to do.
    let jobs = plan_embedding_writes(&store, &units).expect("plan");
    assert!(jobs.is_empty(), "unchanged units must not re-plan");

    // The Embed deviation variant (brief-vocab extension): a write-path
    // model failure surfaces as RecallError::Embed, named — the queue
    // is exhausted, so the next embed must fail through the transport.
    let units3 = vec![EmbedUnit {
        kind: UnitKind::Lore,
        id: "l9",
        text: "never",
    }];
    let err = backfill(&store, &client, &units3, 10)
        .await
        .expect_err("exhausted transport");
    assert!(matches!(err, RecallError::Embed(_)));
}

// --- 4. ranking total order (pin 4) --------------------------------------------

/// RankedItem fixture for the pure `rank` core.
fn item_at(kind: UnitKind, id: &str, score: f64) -> RankedItem {
    RankedItem {
        unit: UnitRef {
            kind,
            id: id.to_string(),
        },
        bucket: Bucket::Episodic,
        score,
        provenance: vec![id.to_string()],
    }
}

#[test]
fn ranking_is_total_order_score_desc_tiebreak_kind_id_asc() {
    // (a) FIXED-VECTOR cosine order: query [1, 0] vs stored
    // [0.9, 0.1] (near-parallel) and [0.1, 0.9] (near-orthogonal) —
    // the cosine order feeds `rank` and must survive it.
    let q = [1.0f32, 0.0];
    let parallel = [0.9f32, 0.1];
    let orthogonal = [0.1f32, 0.9];
    let s_par = cosine_similarity(&q, &parallel);
    let s_orth = cosine_similarity(&q, &orthogonal);
    assert!(s_par > s_orth, "fixed vectors pin the cosine order");
    let sorted = rank(vec![
        item_at(UnitKind::Lore, "far", s_orth),
        item_at(UnitKind::Lore, "near", s_par),
    ]);
    assert_eq!(sorted[0].unit.id, "near");
    assert_eq!(sorted[1].unit.id, "far");

    // (b) TIE-BREAK: equal scores ⇒ kind asc (lore < summary), then
    // id asc — a deterministic total order (D-6).
    let sorted = rank(vec![
        item_at(UnitKind::Summary, "b", 0.5),
        item_at(UnitKind::Lore, "z", 0.5),
        item_at(UnitKind::Summary, "a", 0.5),
        item_at(UnitKind::Lore, "a", 0.9),
    ]);
    let order: Vec<(UnitKind, String)> = sorted
        .iter()
        .map(|i| (i.unit.kind.clone(), i.unit.id.clone()))
        .collect();
    assert_eq!(
        order,
        vec![
            (UnitKind::Lore, "a".to_string()), // highest score first
            (UnitKind::Lore, "z".to_string()), // tie: lore before summary
            (UnitKind::Summary, "a".to_string()),
            (UnitKind::Summary, "b".to_string()),
        ]
    );
}

// --- 5. salience recompute determinism (pin 5) ----------------------------------

#[test]
fn salience_stored_equals_recompute_with_neutral_seams() {
    // Constants pin (D-3 golden values).
    assert_eq!(SALIENCE_BASE, 0.5);
    assert_eq!(RECENCY_DECAY_PER_DAY, 0.02);
    assert_eq!(CANON_BOOST, 0.25);
    assert_eq!(RELATIONSHIP_BONUS, 0.15);
    assert_eq!(PLAYER_ATTENTION_BOOST, 0.2);
    assert_eq!(SALIENT_ANCHOR_THRESHOLD, 0.7);
    assert_eq!(RECENT_DAY_WINDOW, 7);

    // Neutral seams add exactly 0.0 (A4): score = base − decay × age.
    let neutral = SalienceFactors::default();
    assert_eq!(neutral.topic_weight, 0.0);
    assert_eq!(neutral.canon_boost, 0.0);
    assert_eq!(neutral.relationship_bonus, 0.0);
    assert_eq!(neutral.attention_boost, 0.0);
    let expected = SALIENCE_BASE - RECENCY_DECAY_PER_DAY * 5.0;
    assert_eq!(score_salience(10, 5, &neutral), expected);
    // Clamp [0, 1] at both ends.
    assert_eq!(score_salience(100, 0, &neutral), 0.0); // −1.5 → 0.0
    let maxed = SalienceFactors {
        topic_weight: 0.5,
        ..neutral
    };
    assert_eq!(score_salience(10, 10, &maxed), 1.0); // 0.5 + 0.5 → 1.0

    // AC5: the stored row == the pure recompute (same fn, exact).
    let tmp = TempStore::new("salience");
    let store = tmp.create();
    let content = "a summary from day five";
    create_summary(
        &store,
        &SummaryRecord {
            summary_id: "s5".to_string(),
            tier: 1,
            scope: None,
            content: content.to_string(),
            content_hash: sha256_hex(content.as_bytes()),
            source_ids: vec![],
            day: 5,
        },
    )
    .expect("create_summary");
    put_embedding(
        &store,
        UnitKind::Summary,
        "s5",
        &sha256_hex(content.as_bytes()),
        &[0.5, 0.5],
    )
    .expect("put_embedding");
    put_embedding(
        &store,
        UnitKind::Lore,
        "l1",
        &sha256_hex(b"evergreen"),
        &[0.25, 0.75],
    )
    .expect("put_embedding");

    let ctx = RecallContext::new(&store, "sp", 10);
    let (c, _) = salience_stage(&ctx).expect("salience stage");
    // Summary aged 5 days: 0.5 − 0.02×5, scored at the pass day.
    let sal = get_salience(&store, UnitKind::Summary, "s5")
        .expect("get")
        .expect("row");
    assert_eq!(sal.score, expected);
    assert_eq!(sal.scored_day, 10);
    // AC5 pin: recompute through the pass context equals the stored row.
    assert_eq!(
        recompute_salience(&c, UnitKind::Summary, "s5").expect("recompute"),
        sal.score
    );
    // Lore is evergreen: day = current ⇒ no decay.
    let lore = get_salience(&store, UnitKind::Lore, "l1")
        .expect("get")
        .expect("row");
    assert_eq!(lore.score, SALIENCE_BASE);
    // salience_for (backfill path, neutral factors) agrees.
    assert_eq!(
        salience_for(&store, UnitKind::Summary, "s5", 10).expect("salience_for"),
        sal.score
    );
}

// --- 6. compression-check noop wiring (pin 6) ------------------------------------

#[test]
fn compression_check_is_noop_and_parks_none() {
    // A3/T6 contract: the hook is a BARE fn pointer of exactly this
    // type — T6 swaps in its own at pass assembly.
    let hook: CompressionCheck = compression_check_noop;
    let tmp = TempStore::new("compression");
    let store = tmp.create();
    let ctx = RecallContext::new(&store, "cp", 10);
    // T5 default: noop → Ok(None), never raises a request.
    assert!(matches!(hook(&ctx), Ok(None)));
    assert!(matches!(compression_check_noop(&ctx), Ok(None)));
    // The context's default hook IS the noop (RecallContext::new).
    assert!(matches!((ctx.compression_check)(&ctx), Ok(None)));
    // The stage runs the hook and parks None on the context.
    let (out, effects) = compression_check_stage(&ctx).expect("stage");
    assert!(effects.is_empty());
    assert!(out.compression_request.is_none());

    // The request SHAPE T6 fills (field types mirror SummaryRecord).
    let req = CompressionRequest {
        target_tier: 2,
        scope: Some("castle".to_string()),
        source_ids: vec!["hp#0".to_string(), "s1".to_string()],
        day: 10,
    };
    assert_eq!(req.target_tier, 2);
    assert_eq!(req.scope.as_deref(), Some("castle"));
    assert_eq!(req.source_ids, ["hp#0", "s1"]);
    assert_eq!(req.day, 10);
}

// --- 7. embedding write-path content-hash gate (pin 7) ---------------------------

#[test]
fn plan_embedding_writes_skips_unchanged_and_replans_changed() {
    let tmp = TempStore::new("plan-gate");
    let store = tmp.create();
    put_embedding(
        &store,
        UnitKind::Lore,
        "l1",
        &sha256_hex(b"alpha"),
        &[0.5, 0.25],
    )
    .expect("put_embedding");

    // Unchanged text ⇒ skipped (idempotency gate, dal.rs:288).
    let units = vec![EmbedUnit {
        kind: UnitKind::Lore,
        id: "l1",
        text: "alpha",
    }];
    let jobs = plan_embedding_writes(&store, &units).expect("plan");
    assert!(jobs.is_empty(), "unchanged content must not re-plan");

    // Changed text for the SAME id ⇒ re-planned with the new hash.
    let units = vec![EmbedUnit {
        kind: UnitKind::Lore,
        id: "l1",
        text: "beta",
    }];
    let jobs = plan_embedding_writes(&store, &units).expect("plan");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].content_hash, sha256_hex(b"beta"));
    assert_eq!(jobs[0].text, "beta");
    assert_eq!(jobs[0].id, "l1");

    // New ids ⇒ planned; a mixed batch keeps only the to-do work, in
    // input order (the caller's staged txn writes exactly these).
    let units = vec![
        EmbedUnit {
            kind: UnitKind::Lore,
            id: "l1",
            text: "alpha",
        }, // skip: unchanged
        EmbedUnit {
            kind: UnitKind::Summary,
            id: "s1",
            text: "gamma",
        }, // plan: new
        EmbedUnit {
            kind: UnitKind::Lore,
            id: "l2",
            text: "delta",
        }, // plan: new
    ];
    let jobs = plan_embedding_writes(&store, &units).expect("plan");
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].id, "s1");
    assert_eq!(jobs[1].id, "l2");
}
