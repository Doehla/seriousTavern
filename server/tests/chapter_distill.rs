//! T11 integration suite (task 0010): the chapter-distill driver
//! (compaction/chapter_distill.rs, A5/§2.4) — day-range tier-1+2 →
//! ONE tier-3 distillation with the plan/stage split (A7/R3
//! staging-without-commit). Pins the brief's test plan: (a) P4 drill
//! chain tier3→tier2→tier1→chronicle end to end via `summary_sources`;
//! (b) P1 empty-material no-op — zero rows AND zero model calls
//! (`FakeTransport::requests()`), inverted window named; (c) range
//! membership — in-window distilled, out-of-window excluded, boundary
//! days IN, recall order (day, pass_id, step_seq) in the prompt;
//! (d) tier-1-only / tier-2-only / mixed material each yield ONE
//! tier-3 row citing the right `source_ids` (lower tiers survive);
//! (e) staging without internal commit — staged rows visible inside
//! the open txn, absent after abort, durable after checkpoint;
//! (f) determinism — identical inputs ⇒ byte-identical output incl.
//! content hashes. Plus D-4 hash-gate skip and model-failure
//! atomicity (pin 6). Deterministic (D4): FakeTransport canned
//! responses, fixed day numbers, temp store — never wall clock.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::compaction::{
    CHAPTER_DISTILL_KIND, ChapterDistillPlan, CompactionContext, CompactionError, CompactionReport,
    content_hash_of, plan_chapter_distill, stage_chapter_distill,
};
use serious_tavern::llm::{
    EnvFn, FakeTransport, GenParams, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::memory::{SummaryRecord, create_summary, list_summaries, summary_sources};
use serious_tavern::store::Store;
// --- fixtures (compaction.rs pattern; sum_client exposes the transport) ---------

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
            "st-chdistill-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        TempStore { path }
    }

    fn create(&self) -> Store {
        let store = Store::create(&self.path).expect("Store::create");
        serious_tavern::memory::ensure_tables(&store).expect("memory ensure_tables");
        store
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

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

/// Client wired to a canned-response transport, summarization role
/// mapped — and the transport handle RETURNED so P1 can assert
/// `requests()` (compaction.rs sum_client hides it).
fn sum_client(responses: Vec<Value>) -> (LlmClient, Arc<FakeTransport>) {
    let transport = Arc::new(FakeTransport::new(responses));
    let mut config = LlmConfig::default();
    config
        .profiles
        .insert("s".to_string(), prof("http://x/v1", "sum"));
    config.roles.insert(Role::Summarization, "s".to_string());
    let handle: Arc<FakeTransport> = Arc::clone(&transport);
    let client = LlmClient::with_env(
        env_from(&[]),
        Arc::new(Registry::new(config).expect("reg")),
        handle,
    );
    (client, transport)
}

/// Canned chat-completions response carrying `content` (parse_chat shape).
fn digest(content: &str) -> Value {
    json!({"choices": [{"message": {"content": content}}]})
}

/// Seed one summary row (any tier) — content `summary {id}`, deterministic.
fn seed_summary(
    store: &Store,
    id: &str,
    tier: i64,
    scope: Option<&str>,
    day: i64,
    sources: &[&str],
) {
    let content = format!("summary {id}");
    create_summary(
        store,
        &SummaryRecord {
            summary_id: id.to_string(),
            tier,
            scope: scope.map(str::to_string),
            content: content.clone(),
            content_hash: content_hash_of(&content),
            source_ids: sources.iter().map(|s| (*s).to_string()).collect(),
            day,
        },
    )
    .expect("seed summary");
}

/// Every tier-3 row in the store (the output tier the driver produces).
fn tier3_rows(store: &Store) -> Vec<SummaryRecord> {
    list_summaries(store, Some(3), None).expect("list tier-3")
}

/// Walk the drill chain from one summary id down to tier 0 via the
/// `summary_sources` library fn (P4, retrieval.rs precedent): every
/// source that resolves to another summary row is followed (visited set
/// bounds the DAG); a source that is NOT a summary row (`UnknownSummary`)
/// is a tier-0 chronicle id — a leaf. Returns the sorted, deduped leaf
/// set (the reachable chronicle ids).
fn drill_to_chronicle(store: &Store, start: &str) -> Vec<String> {
    let mut leaves: Vec<String> = Vec::new();
    let mut stack = vec![start.to_string()];
    let mut visited: Vec<String> = Vec::new();
    while let Some(id) = stack.pop() {
        if visited.contains(&id) {
            continue;
        }
        visited.push(id.clone());
        match summary_sources(store, &id) {
            Ok(sources) => stack.extend(sources),
            // Not a summary row ⇒ tier-0 chronicle id (the drill terminus).
            Err(_) => leaves.push(id),
        }
    }
    leaves.sort();
    leaves.dedup();
    leaves
}

// --- (c) range membership: day-INCLUSIVE window, boundary days IN ----------------

#[tokio::test]
async fn window_membership_inclusive_boundaries_and_recall_order() {
    let ts = TempStore::new("window");
    let store = ts.create();
    // Out-of-window below + ABOVE, both boundary days IN, a tier-3 row
    // (output tier — never material), and a cross-pass in-window row.
    seed_summary(&store, "p1#0", 1, None, 9, &["chron.x"]); // out (below)
    seed_summary(&store, "p1#1", 1, None, 10, &["chron.a"]); // boundary IN
    seed_summary(&store, "p1#2", 2, None, 12, &["p1#1"]); // in
    seed_summary(&store, "p2#0", 1, None, 12, &["chron.b"]); // in, other pass
    seed_summary(&store, "p1#3", 2, None, 15, &["p1#2"]); // boundary IN
    seed_summary(&store, "p1#4", 1, None, 16, &["chron.y"]); // out (above)
    seed_summary(&store, "p1#9", 3, None, 12, &["p1#2"]); // tier-3: never

    let (client, transport) = sum_client(vec![digest("distillate W")]);
    let mut ctx = CompactionContext::new(&store, "p7", 15);
    let plan = plan_chapter_distill(&mut ctx, &client, 10, 15)
        .await
        .expect("plan");

    // In-window tier-1/2 material ONLY — sorted source ids (P4).
    let ChapterDistillPlan::Write { record } = &plan else {
        panic!("in-window material must distill, got {plan:?}");
    };
    let expected: Vec<String> = ["p1#1", "p1#2", "p2#0", "p1#3"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    // sorted() is lexicographic: p1#1 < p1#2 < p1#3 < p2#0.
    let mut expected_sorted = expected.clone();
    expected_sorted.sort();
    assert_eq!(record.source_ids, expected_sorted, "in-window ids only");
    assert_eq!(record.tier, 3);
    assert_eq!(record.day, 15, "row day = pass-injected day");

    // The model saw exactly the in-window material, in recall order
    // (day, pass_id, step_seq): p1#1 (d10) < p1#2 (d12,p1) < p2#0
    // (d12,p2) < p1#3 (d15) — and NOT the out-of-window rows.
    let body = transport.requests().remove(0).body;
    assert!(body.contains(CHAPTER_DISTILL_KIND), "kind in prompt");
    let pos = |id: &str| body.find(&format!("[{id}]")).expect("material line");
    assert!(pos("p1#1") < pos("p1#2"), "recall order d10 < d12");
    assert!(pos("p1#2") < pos("p2#0"), "recall order pass p1 < p2");
    assert!(pos("p2#0") < pos("p1#3"), "recall order d12 < d15");
    assert!(!body.contains("p1#0"), "out-of-window below excluded");
    assert!(!body.contains("p1#4"), "out-of-window above excluded");
    assert!(!body.contains("p1#9"), "tier-3 never re-distilled");
}

// --- (d) material shapes: tier-1-only / tier-2-only / mixed -----------------------

/// ONE shared shape check: stage a plan over a window and pin the
/// single tier-3 row it produces (id, tier, sources, report) + the
/// supersede-never-delete survival of the material tiers.
async fn stage_and_pin_tier3(
    store: &Store,
    client: &LlmClient,
    ctx: &mut CompactionContext<'_>,
    from: i64,
    to: i64,
    expected_sources: &[&str],
    content: &str,
) -> SummaryRecord {
    let plan = plan_chapter_distill(ctx, client, from, to)
        .await
        .expect("plan");
    assert!(
        matches!(plan, ChapterDistillPlan::Write { .. }),
        "material must distill: {plan:?}"
    );
    let report = stage_chapter_distill(ctx, plan).expect("stage");
    assert_eq!(report.distilled, 1, "exactly ONE tier-3 row");
    assert_eq!(report.skipped, 0);
    let rows = tier3_rows(store);
    assert_eq!(rows.len(), 1, "exactly ONE tier-3 row staged");
    let row = &rows[0];
    assert_eq!(row.tier, 3);
    assert_eq!(row.content, content);
    assert_eq!(row.content_hash, content_hash_of(content));
    let mut expected: Vec<String> = expected_sources.iter().map(|s| (*s).to_string()).collect();
    expected.sort();
    assert_eq!(row.source_ids, expected, "source_ids = consumed tier ids");
    row.clone()
}

#[tokio::test]
async fn tier1_only_material_distills_one_tier3_row() {
    let ts = TempStore::new("t1only");
    let store = ts.create();
    seed_summary(&store, "s1#0", 1, None, 10, &["chron.a"]);
    seed_summary(&store, "s1#1", 1, None, 11, &["chron.b"]);

    let (client, _) = sum_client(vec![digest("distillate T1")]);
    let mut ctx = CompactionContext::new(&store, "p9", 11);
    let row = stage_and_pin_tier3(
        &store,
        &client,
        &mut ctx,
        10,
        11,
        &["s1#0", "s1#1"],
        "distillate T1",
    )
    .await;
    assert_eq!(row.summary_id, "p9#0", "id derived pass#seq");
    // Supersede-never-delete: the tier-1 material survives.
    assert_eq!(list_summaries(&store, Some(1), None).expect("t1").len(), 2);
}

#[tokio::test]
async fn tier2_only_material_distills_one_tier3_row() {
    let ts = TempStore::new("t2only");
    let store = ts.create();
    seed_summary(&store, "s2#0", 2, None, 10, &["s1#0"]);
    seed_summary(&store, "s2#1", 2, None, 12, &["s1#1"]);

    let (client, _) = sum_client(vec![digest("distillate T2")]);
    let mut ctx = CompactionContext::new(&store, "p9", 12);
    let row = stage_and_pin_tier3(
        &store,
        &client,
        &mut ctx,
        10,
        12,
        &["s2#0", "s2#1"],
        "distillate T2",
    )
    .await;
    assert_eq!(row.summary_id, "p9#0");
    assert_eq!(list_summaries(&store, Some(2), None).expect("t2").len(), 2);
}

#[tokio::test]
async fn mixed_material_distills_one_tier3_row_citing_both_tiers() {
    let ts = TempStore::new("mixed");
    let store = ts.create();
    seed_summary(&store, "s1#0", 1, None, 10, &["chron.a"]);
    seed_summary(&store, "s2#0", 2, None, 11, &["s1#0"]);
    seed_summary(&store, "s1#1", 1, None, 12, &["chron.b"]);
    seed_summary(&store, "s1#2", 1, None, 20, &["chron.c"]); // out of window

    let (client, _) = sum_client(vec![digest("distillate M")]);
    let mut ctx = CompactionContext::new(&store, "p9", 12);
    ctx.current_scope = Some("scope.region.theland".to_string());
    let row = stage_and_pin_tier3(
        &store,
        &client,
        &mut ctx,
        10,
        12,
        &["s1#0", "s2#0", "s1#1"],
        "distillate M",
    )
    .await;
    assert_eq!(row.scope.as_deref(), Some("scope.region.theland"));
    assert_eq!(
        list_summaries(&store, Some(1), None).expect("t1").len(),
        3,
        "tier-1 material survives"
    );
    assert_eq!(list_summaries(&store, Some(2), None).expect("t2").len(), 1);
}

// --- (b) P1: empty material ⇒ no-op, NO model call, zero writes -------------------

#[tokio::test]
async fn empty_material_is_a_pinned_noop() {
    let ts = TempStore::new("noop");
    let store = ts.create();
    // Material-free store shapes: only out-of-window rows and a tier-3
    // row inside the window — neither is distill material.
    seed_summary(&store, "s1#0", 1, None, 5, &["chron.a"]); // out (below)
    seed_summary(&store, "s1#1", 1, None, 20, &["chron.b"]); // out (above)
    seed_summary(&store, "s3#0", 3, None, 12, &["s1#0"]); // tier-3: never

    let (client, transport) = sum_client(vec![digest("never called")]);
    let mut ctx = CompactionContext::new(&store, "p7", 12);
    let plan = plan_chapter_distill(&mut ctx, &client, 10, 15)
        .await
        .expect("plan");

    // P1: Noop — no tier-3 row, NO model call, zero writes.
    assert!(
        matches!(plan, ChapterDistillPlan::Noop { .. }),
        "empty material must be Noop, got {plan:?}"
    );
    assert_eq!(ctx.next_step_seq, 0, "Noop consumes no id");
    assert!(transport.requests().is_empty(), "P1: NO model call");

    // Staging a Noop writes NOTHING and returns the no-op report
    // verbatim (uniform pipeline stage call).
    let report = stage_chapter_distill(&mut ctx, plan).expect("stage noop");
    assert_eq!(
        report,
        CompactionReport {
            watermark_after: Some(12), // derived: max day over tier 2/3
            ..CompactionReport::default()
        },
        "no-op report carries the durable watermark"
    );
    assert_eq!(report.distilled, 0);
    let rows = tier3_rows(&store);
    assert_eq!(
        rows.iter()
            .map(|r| r.summary_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s3#0"],
        "zero rows written — only the pre-seeded tier-3 row exists"
    );
    assert!(transport.requests().is_empty(), "stage writes nothing");

    // An inverted window is a NAMED refusal, never silent.
    let err = plan_chapter_distill(&mut ctx, &client, 15, 10)
        .await
        .expect_err("inverted window refused");
    assert!(matches!(err, CompactionError::InvalidPlan { .. }), "{err}");
    assert!(transport.requests().is_empty(), "still no model call");
}

// --- (a) P4: drill chain tier3→tier2→tier1→chronicle via summary_sources ---------

#[tokio::test]
async fn drill_chain_holds_end_to_end_via_summary_sources() {
    let ts = TempStore::new("drill");
    let store = ts.create();
    // tier-1 rows cite chronicle ids; a tier-2 row cites a tier-1 row.
    seed_summary(&store, "s1#0", 1, None, 10, &["chron.a", "chron.b"]);
    seed_summary(&store, "s1#1", 1, None, 11, &["chron.b"]);
    seed_summary(&store, "s2#0", 2, None, 12, &["s1#0"]);

    let (client, _) = sum_client(vec![digest("distillate D")]);
    let mut ctx = CompactionContext::new(&store, "p9", 12);
    let plan = plan_chapter_distill(&mut ctx, &client, 10, 12)
        .await
        .expect("plan");
    assert!(
        matches!(plan, ChapterDistillPlan::Write { .. }),
        "material must distill"
    );
    stage_chapter_distill(&mut ctx, plan).expect("stage");
    let top = &tier3_rows(&store)[0];
    assert_eq!(top.summary_id, "p9#0");

    // Hop 1 (tier3→tier2/tier1): the distillate cites the consumed
    // tier ids — P4's source_ids contract.
    let sources = summary_sources(&store, &top.summary_id).expect("tier-3 sources");
    assert_eq!(
        sources,
        vec!["s1#0".to_string(), "s1#1".to_string(), "s2#0".to_string()],
        "tier-3 cites the consumed tier ids (sorted)"
    );

    // Full walk: tier3 → tier2 → tier1 → chronicle terminus. Every
    // chronicle id behind the material is reachable through the
    // summary_sources chain alone (retrieval.rs precedent, no harness).
    let leaves = drill_to_chronicle(&store, &top.summary_id);
    assert_eq!(
        leaves,
        vec!["chron.a".to_string(), "chron.b".to_string()],
        "drill chain reaches the chronicle ids"
    );
}

// --- (e) staging WITHOUT internal commit (A7/R3; T10 atomicity mirror) -----------

#[tokio::test]
async fn staged_distillate_is_visible_in_open_txn_and_gone_after_abort() {
    let ts = TempStore::new("staging-abort");
    let store = ts.create();
    seed_summary(&store, "s1#0", 1, None, 10, &["chron.a"]);

    let (client, _) = sum_client(vec![digest("distillate S")]);
    let mut ctx = CompactionContext::new(&store, "p9", 12);
    store.begin().expect("begin");
    let plan = plan_chapter_distill(&mut ctx, &client, 10, 12)
        .await
        .expect("plan");
    let report = stage_chapter_distill(&mut ctx, plan).expect("stage");
    assert_eq!(report.distilled, 1);
    assert_eq!(report.watermark_after, Some(12), "staged row counts");

    // The staged row is visible INSIDE the open txn (same-connection
    // read — uncommitted state), the pipeline's collect-window view.
    assert_eq!(tier3_rows(&store).len(), 1, "staged row visible");

    // ABORT proof (T10 pattern): the staged distillate is discarded —
    // no commit happened inside the driver (A7/R3).
    store.abort().expect("abort");
    assert!(tier3_rows(&store).is_empty(), "abort discards the row");
    // The material tier is untouched by the aborted stage.
    assert_eq!(list_summaries(&store, Some(1), None).expect("t1").len(), 1);
}

#[tokio::test]
async fn staged_distillate_is_durable_after_checkpoint_barrier() {
    let ts = TempStore::new("staging-commit");
    let store = ts.create();
    seed_summary(&store, "s1#0", 1, None, 10, &["chron.a"]);

    let (client, _) = sum_client(vec![digest("distillate C")]);
    let mut ctx = CompactionContext::new(&store, "p9", 12);
    store.begin().expect("begin");
    let plan = plan_chapter_distill(&mut ctx, &client, 10, 12)
        .await
        .expect("plan");
    stage_chapter_distill(&mut ctx, plan).expect("stage");

    // The barrier commits what the pipeline staged — the driver never
    // committed on its own (the row above was uncommitted until now).
    store
        .checkpoint("p9", "t11 staging test")
        .expect("checkpoint");
    let rows = tier3_rows(&store);
    assert_eq!(rows.len(), 1, "committed row durable");
    assert_eq!(rows[0].content, "distillate C");
    assert_eq!(rows[0].content_hash, content_hash_of("distillate C"));
}

// --- D-4 idempotency + pin 6 (model-failure atomicity) ----------------------------

#[tokio::test]
async fn hash_gate_skips_an_unchanged_rerun() {
    let ts = TempStore::new("gate");
    let store = ts.create();
    seed_summary(&store, "s1#0", 1, None, 10, &["chron.a"]);

    // First run: stage + commit through the barrier.
    let (client, transport) = sum_client(vec![digest("distillate G"), digest("distillate G")]);
    let mut ctx = CompactionContext::new(&store, "p9", 12);
    store.begin().expect("begin");
    let plan = plan_chapter_distill(&mut ctx, &client, 10, 12)
        .await
        .expect("plan");
    stage_chapter_distill(&mut ctx, plan).expect("stage");
    store
        .checkpoint("p9", "t11 gate first run")
        .expect("checkpoint");

    // Re-run with UNCHANGED material + fresh allocator state: same
    // derived id, same content hash ⇒ Skipped, zero writes. The model
    // call STILL happened (ordering: model FIRST, gate after — pin 6).
    let mut ctx2 = CompactionContext::new(&store, "p9", 12);
    let plan2 = plan_chapter_distill(&mut ctx2, &client, 10, 12)
        .await
        .expect("re-plan");
    assert!(
        matches!(plan2, ChapterDistillPlan::Skipped { .. }),
        "unchanged material must skip, got {plan2:?}"
    );
    let report = stage_chapter_distill(&mut ctx2, plan2).expect("stage skipped");
    assert_eq!(report.skipped, 1);
    assert_eq!(report.distilled, 0, "skip writes nothing");
    assert_eq!(tier3_rows(&store).len(), 1, "row count unchanged");
    // 2 calls total: the first run's + the re-plan's. The re-plan's
    // call is the proof — the model ran FIRST, then the gate skipped
    // the write (ordering: model call before hash gate, pin 6).
    assert_eq!(transport.requests().len(), 2, "model call before the gate");
}

#[tokio::test]
async fn failed_model_call_writes_nothing() {
    let ts = TempStore::new("model-fail");
    let store = ts.create();
    seed_summary(&store, "s1#0", 1, None, 10, &["chron.a"]);

    // Exhausted fake ⇒ the model call fails (pin 6: nothing written).
    let (client, transport) = sum_client(vec![]);
    let mut ctx = CompactionContext::new(&store, "p9", 12);
    let err = plan_chapter_distill(&mut ctx, &client, 10, 12)
        .await
        .expect_err("model failure surfaces");
    assert!(matches!(err, CompactionError::ModelCall(_)), "{err}");
    assert!(tier3_rows(&store).is_empty(), "zero rows written");
    assert_eq!(transport.requests().len(), 1, "the call was attempted");
    // The material tier is intact — the failed transition never commits.
    assert_eq!(list_summaries(&store, Some(1), None).expect("t1").len(), 1);
}

// --- (f) determinism: identical inputs ⇒ byte-identical output ---------------------

#[tokio::test]
async fn identical_inputs_produce_byte_identical_output() {
    // Two INDEPENDENT stores, identical seeds, identical canned
    // responses, identical contexts — the whole output (model prompt
    // body, distillate content, content hash, ids, sources) must be
    // byte-identical (D4: no wall clock, no randomness anywhere).
    async fn det_run(label: &str) -> (SummaryRecord, SummaryRecord, CompactionReport, String) {
        let ts = TempStore::new(label);
        let store = ts.create();
        seed_summary(&store, "s1#0", 1, None, 10, &["chron.a"]);
        seed_summary(&store, "s2#0", 2, None, 11, &["s1#0"]);
        let (client, transport) = sum_client(vec![digest("distillate DET")]);
        let mut ctx = CompactionContext::new(&store, "p9", 12);
        ctx.current_scope = Some("scope.region.theland".to_string());
        let plan = plan_chapter_distill(&mut ctx, &client, 10, 12)
            .await
            .expect("plan");
        let record = match &plan {
            ChapterDistillPlan::Write { record } => record.clone(),
            other => panic!("material must distill, got {other:?}"),
        };
        let report = stage_chapter_distill(&mut ctx, plan).expect("stage");
        let stored = tier3_rows(&store).remove(0);
        let body = transport.requests().remove(0).body;
        (record, stored, report, body)
    }

    let (plan_a, stored_a, report_a, body_a) = det_run("det-a").await;
    let (plan_b, stored_b, report_b, body_b) = det_run("det-b").await;

    assert_eq!(body_a, body_b, "byte-identical model prompt");
    assert_eq!(plan_a, plan_b, "byte-identical distillate value");
    assert_eq!(stored_a, stored_b, "byte-identical stored row");
    assert_eq!(report_a, report_b, "byte-identical report");
    assert_eq!(
        plan_a.content_hash,
        content_hash_of(&plan_a.content),
        "hash matches content"
    );
    assert_eq!(plan_a.content_hash, stored_a.content_hash);
}
