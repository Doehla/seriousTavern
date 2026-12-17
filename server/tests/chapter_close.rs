//! T11 close-pipeline integration suite (task 0010): the caller-driven
//! chapter-close driver (chapters/close.rs, A7/R3 + §2.5) — guards →
//! zero-write distill plan → ONE staged txn (row + close event +
//! tier-3 distillate) → checkpoint barrier → idempotent save tag.
//! Pins the brief's acceptance list: happy path (closed chapter +
//! pinned close event + distillate + resolvable tag + P4 drill),
//! R3 failure injections (model failure / staging collision ⇒ store
//! byte-invariant, nothing commits), P1 empty-material no-op close,
//! tag idempotency + P2 adjacency enforcement, and determinism
//! across two independent stores. Deterministic (D4): FakeTransport
//! canned responses, fixed day numbers, temp store — never wall clock.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::chapters::close::close_tag_slug;
use serious_tavern::chapters::{
    Chapter, ChapterError, close_chapter_pipeline, ensure_close_tag, get_chapter, open_chapter,
};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter};
use serious_tavern::compaction::{
    CompactionContext, CompactionError, CompactionReport, content_hash_of,
};
use serious_tavern::ids::EntityId;
use serious_tavern::llm::{
    EnvFn, FakeTransport, GenParams, LlmClient, LlmConfig, Profile, Registry, Role, WireFormat,
};
use serious_tavern::memory::{SummaryRecord, create_summary, list_summaries, summary_sources};
use serious_tavern::store::refs::{RefError, RefKind, RefName};
use serious_tavern::store::{Store, StoreError, StoreWrite, WriteOp};
use serious_tavern::visibility::Visibility;

// --- fixtures (chapters.rs + chapter_distill.rs patterns) ----------------------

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
            "st-chapter-close-{}-{}-{}.doltlite",
            std::process::id(),
            n,
            label
        ));
        Self { path }
    }

    fn path(&self) -> &PathBuf {
        &self.path
    }

    fn create(&self) -> Store {
        Store::create(self.path()).expect("Store::create")
    }

    fn reopen(&self) -> Store {
        Store::open(self.path()).expect("Store::open")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid id")
}

/// All chronicle rows with scope `chapter` + the given rtype (the
/// lifecycle event queries — deterministic order from `chronicle::query`).
fn chapter_events(store: &Store, rtype: &str) -> Vec<ChronicleRecord> {
    chronicle::query(
        store,
        &RecordFilter {
            scope: Some("chapter".to_string()),
            rtype: Some(rtype.to_string()),
            ..Default::default()
        },
        None,
    )
    .expect("query chronicle")
}

// --- LLM fixtures (chapter_distill.rs verbatim) ---------------------------------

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
/// mapped — and the transport handle RETURNED so tests can assert
/// `requests()` (P1: zero model calls on empty material).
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

// --- material seeding (chapter_distill.rs patterns) ------------------------------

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

/// Seed one REAL chronicle row (raw insert — the drill terminus the
/// distillate's source chain resolves down to; collision-test shape).
fn seed_chronicle_row(store: &Store, row_id: &str, day: i64) {
    store
        .apply_write(&StoreWrite {
            table: "chronicle".to_string(),
            op: WriteOp::Insert,
            row: json!({
                "id": row_id,
                "pass_id": "pseed",
                "step_seq": 0,
                "day": day,
                "scope": "fixture",
                "type": "fixture.seed",
                "payload": "{}",
                "visibility": "gm",
                "provenance": "authored",
            }),
        })
        .expect("seed chronicle row");
}

/// Seed in-window distill material: ONE real chronicle row (day 10),
/// a tier-1 row citing it (day 10), and a tier-2 row citing the
/// tier-1 (day 11) — the P4 drill chain terminus is a REAL chronicle id.
fn seed_material(store: &Store) {
    seed_chronicle_row(store, "pc#0", 10);
    seed_summary(store, "pt#0", 1, None, 10, &["pc#0"]);
    seed_summary(store, "pt#1", 2, None, 11, &["pt#0"]);
}

/// Every tier-3 row in the store (the output tier the pipeline produces).
fn tier3_rows(store: &Store) -> Vec<SummaryRecord> {
    list_summaries(store, Some(3), None).expect("list tier-3")
}

/// Walk the drill chain from one summary id down to tier 0 via the
/// `summary_sources` library fn (P4, retrieval.rs precedent): every
/// source that resolves to another summary row is followed; a source
/// that is NOT a summary row is a tier-0 chronicle id — a leaf.
/// Returns the sorted, deduped leaf set (the reachable chronicle ids).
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

/// The committed chronicle content hash at HEAD (byte-invariance pin:
/// a failed run commits nothing ⇒ HEAD never moves ⇒ hash identical).
fn chronicle_head_hash(store: &Store) -> String {
    store
        .table_content_hash("chronicle", "HEAD")
        .expect("content hash at HEAD")
}

// --- (1) happy path: close commits distillate + event + tag (acceptance 1, 2) -----

#[tokio::test]
async fn happy_path_closes_chapter_with_distillate_and_tag() {
    let ts = TempStore::new("happy");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open");
    seed_material(&store);

    let (client, transport) = sum_client(vec![digest("distillate D")]);
    let mut ctx = CompactionContext::new(&store, "pd", 20);
    let outcome = close_chapter_pipeline(&store, &cid, 20, "pclose", 1, &client, &mut ctx)
        .await
        .expect("pipeline must succeed");

    // (a) the chapter row is CLOSED with the fixed range (T10 shape).
    assert_eq!(
        outcome.chapter,
        Chapter {
            chapter_id: cid.clone(),
            open_day: 10,
            close_day: Some(20),
        }
    );
    let row = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(!row.is_open());
    assert_eq!(row.close_day, Some(20));

    // (b) exactly ONE close event — T10 shape verbatim (A5 payload).
    let closes = chapter_events(&store, "chapter.close");
    assert_eq!(closes.len(), 1, "exactly one close event: {closes:?}");
    let ev = &closes[0];
    assert_eq!(ev.pass_id, "pclose");
    assert_eq!(ev.step_seq, 1);
    assert_eq!(ev.day, 20); // row day = boundary day (A5, derived)
    assert_eq!(ev.scope, "chapter");
    assert_eq!(ev.rtype, "chapter.close");
    assert_eq!(ev.visibility, Visibility::Gm);
    assert_eq!(ev.provenance, Provenance::Authored);
    assert_eq!(
        ev.payload,
        json!({
            "chapter_id": "chapter.act.one",
            "range": { "from": 10, "to": 20 },
        })
    );

    // (c) the tier-3 distillate: ONE row, content = model digest,
    // sources = the consumed tier ids (acceptance 1, P4).
    assert_eq!(outcome.report.distilled, 1);
    assert_eq!(outcome.report.skipped, 0);
    let mut rows = tier3_rows(&store);
    assert_eq!(rows.len(), 1, "exactly ONE tier-3 row");
    let top = rows.remove(0);
    assert_eq!(top.summary_id, "pd#0");
    assert_eq!(top.tier, 3);
    assert_eq!(top.content, "distillate D");
    assert_eq!(top.content_hash, content_hash_of("distillate D"));
    assert_eq!(top.source_ids, vec!["pt#0".to_string(), "pt#1".to_string()]);
    assert_eq!(transport.requests().len(), 1, "exactly one model call");

    // (d) P4 drill: distillate → summary_sources → tier ids →
    //     chronicle terminus — through the LIBRARY path alone.
    assert_eq!(
        drill_to_chronicle(&store, &top.summary_id),
        vec!["pc#0".to_string()],
        "the drill chain reaches the chronicle id"
    );

    // (e) the tag: deterministic slug, anchored at the barrier commit,
    // resolvable (acceptance 2).
    assert_eq!(outcome.tag.slug, "one-close");
    assert_eq!(outcome.tag.kind, RefKind::Tag);
    assert_eq!(
        outcome.tag.name,
        RefName::parse("save.tag.one-close").expect("parse")
    );
    assert_eq!(
        outcome.tag.commit_hash, outcome.checkpoint.commit_hash,
        "P2: the tag anchors the BARRIER commit"
    );
    let resolved = store.resolve(&outcome.tag.name).expect("resolve tag");
    assert_eq!(resolved, outcome.tag);
}

// --- (2) R3 injection 1: model failure ⇒ NOTHING commits (acceptance 5) -----------

#[tokio::test]
async fn model_failure_before_barrier_leaves_store_byte_unchanged() {
    let ts = TempStore::new("model-fail-pipe");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open");
    seed_material(&store);
    let before = chronicle_head_hash(&store);

    // Exhausted fake ⇒ the plan's model call fails BEFORE the txn
    // opens — there is nothing to abort (pin 6).
    let (client, transport) = sum_client(vec![]);
    let mut ctx = CompactionContext::new(&store, "pd", 20);
    let err = close_chapter_pipeline(&store, &cid, 20, "pclose", 1, &client, &mut ctx)
        .await
        .expect_err("model failure surfaces");
    assert!(
        matches!(err, ChapterError::Distill(ref e) if matches!(e, CompactionError::ModelCall(_))),
        "the named model failure rides the Distill variant: {err}"
    );
    assert_eq!(transport.requests().len(), 1, "the call was attempted");

    // Byte-invariance: HEAD never moved; nothing staged, nothing
    // committed; the chapter is STILL OPEN; the material is intact.
    assert_eq!(chronicle_head_hash(&store), before, "HEAD unmoved");
    let row = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(row.is_open(), "the chapter is STILL OPEN");
    assert!(chapter_events(&store, "chapter.close").is_empty());
    assert!(tier3_rows(&store).is_empty(), "zero tier-3 rows");
    assert_eq!(list_summaries(&store, Some(1), None).expect("t1").len(), 1);
    assert_eq!(list_summaries(&store, Some(2), None).expect("t2").len(), 1);
}

// --- (3) R3 injection 2: staging collision ⇒ abort ⇒ nothing commits --------------

#[tokio::test]
async fn staging_collision_aborts_the_whole_close() {
    let ts = TempStore::new("collision-pipe");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open");
    seed_material(&store);

    // Pre-insert the colliding chronicle id the close event derives
    // ({pass}#{step} = "pcol#1") — the REAL duplicate-id channel
    // (T10 atomicity precedent, no mocks).
    seed_chronicle_row(&store, "pcol#1", 99);
    let before = chronicle_head_hash(&store);

    // The model call SUCCEEDS (the plan is Write) — the failure rides
    // the staged append, AFTER the plan: the abort must discard it all.
    let (client, _) = sum_client(vec![digest("distillate D")]);
    let mut ctx = CompactionContext::new(&store, "pd", 20);
    let err = close_chapter_pipeline(&store, &cid, 20, "pcol", 1, &client, &mut ctx)
        .await
        .expect_err("collision must abort");
    assert!(matches!(err, ChapterError::Store(_)), "{err}");
    assert!(err.to_string().contains("pcol#1"), "pins the id: {err}");

    // Byte-invariance + the key abort proof: the staged chapters
    // UPDATE rolled back — the row is STILL OPEN; no event, no
    // distillate, HEAD unmoved.
    assert_eq!(chronicle_head_hash(&store), before, "HEAD unmoved");
    let row = get_chapter(&store, &cid).expect("get").expect("row");
    assert!(row.is_open(), "the staged close rolled back");
    assert!(chapter_events(&store, "chapter.close").is_empty());
    assert!(tier3_rows(&store).is_empty());
}

// --- (4) P1: empty-material close is a PINNED no-op (acceptance 6) ----------------

#[tokio::test]
async fn empty_material_close_is_a_pinned_noop() {
    let ts = TempStore::new("noop-pipe");
    let store = ts.create();
    let cid = id("chapter.act.one");
    open_chapter(&store, &cid, 10, "popen", 0).expect("open");
    // Material-free window shapes: out-of-window tiers + a tier-3 row.
    seed_summary(&store, "s1#0", 1, None, 5, &["chron.a"]); // out (below)
    seed_summary(&store, "s1#1", 1, None, 20, &["chron.b"]); // out (above)
    seed_summary(&store, "s3#0", 3, None, 12, &["s1#0"]); // tier-3: never

    let (client, transport) = sum_client(vec![digest("never called")]);
    let mut ctx = CompactionContext::new(&store, "pd", 15);
    let outcome = close_chapter_pipeline(&store, &cid, 15, "pclose", 1, &client, &mut ctx)
        .await
        .expect("the no-op close still commits");

    // P1: the close COMMITS (row + event + tag) but the distill is a
    // pinned no-op: NO model call, zero counts, zero new tier-3 rows.
    assert!(transport.requests().is_empty(), "P1: NO model call");
    assert_eq!(
        outcome.report,
        CompactionReport {
            watermark_after: Some(12), // derived: max day over tier 2/3
            ..CompactionReport::default()
        },
        "the no-op report carries the durable watermark"
    );
    assert_eq!(outcome.chapter.close_day, Some(15));
    let row = get_chapter(&store, &cid).expect("get").expect("row");
    assert_eq!(row.close_day, Some(15), "the close still commits");
    assert_eq!(chapter_events(&store, "chapter.close").len(), 1);
    let rows = tier3_rows(&store);
    assert_eq!(
        rows.iter()
            .map(|r| r.summary_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s3#0"],
        "zero rows written — only the pre-seeded tier-3 row exists"
    );

    // The tag still exists (the close is real even when the distill
    // is empty), and the Noop consumed no allocator id.
    let name = RefName::parse(&format!("save.tag.{}", close_tag_slug(&cid))).expect("parse");
    assert!(store.resolve(&name).is_ok(), "the tag exists");
    assert_eq!(ctx.next_step_seq, 0, "Noop consumes no allocator id");
}

// --- (5) tag idempotency (A6) + P2 adjacency enforcement -------------------------

#[tokio::test]
async fn tag_is_idempotent_and_p2_adjacency_is_enforced() {
    // (a) A full pipeline run creates the tag anchored at the barrier.
    let ts = TempStore::new("tag-idem");
    let tag;
    let ckpt_hash;
    {
        let store = ts.create();
        let cid = id("chapter.act.one");
        open_chapter(&store, &cid, 10, "popen", 0).expect("open");
        seed_material(&store);
        let (client, _) = sum_client(vec![digest("distillate D")]);
        let mut ctx = CompactionContext::new(&store, "pd", 20);
        let outcome = close_chapter_pipeline(&store, &cid, 20, "pclose", 1, &client, &mut ctx)
            .await
            .expect("pipeline");
        tag = outcome.tag.clone();
        ckpt_hash = outcome.checkpoint.commit_hash.clone();
        assert_eq!(tag.commit_hash, ckpt_hash, "P2: tag anchors the barrier");

        // Idempotent re-entry returns the EXISTING handle (A6: never
        // a hard failure) — resolve wins over create, anchor or not.
        let at = store
            .resolve(&outcome.checkpoint.ref_name)
            .expect("resolve ckpt");
        let again = ensure_close_tag(&store, &cid, &at).expect("idempotent re-tag");
        assert_eq!(again, tag);
    } // ctx + store dropped

    // (b) PERSISTENCE: the post-tag bookkeeping commit made the ref
    // registry rows durable — a reopen resolves the SAME handle.
    let reopened = ts.reopen();
    let name = RefName::parse(&format!(
        "save.tag.{}",
        close_tag_slug(&id("chapter.act.one"))
    ))
    .expect("parse");
    let persisted = reopened.resolve(&name).expect("tag persists across reopen");
    assert_eq!(persisted.name, tag.name);
    assert_eq!(persisted.kind, RefKind::Tag);
    assert_eq!(persisted.slug, "one-close");
    assert_eq!(persisted.commit_hash, ckpt_hash);
    drop(reopened);

    // (c) P2 ENFORCEMENT: a stale anchor (HEAD moved past it) trips
    // create_tag's guard_head — NotHead, the named adjacency refusal.
    let ts2 = TempStore::new("p2-stale");
    let store = ts2.create();
    let info = store.checkpoint("pX", "anchor").expect("first checkpoint");
    seed_chronicle_row(&store, "later#0", 1); // joins the open txn
    store.commit("move head past the anchor").expect("commit");
    let at = store.resolve(&info.ref_name).expect("resolve stale anchor");
    let err = ensure_close_tag(&store, &id("chapter.act.two"), &at)
        .expect_err("stale anchor must be refused");
    assert!(
        matches!(
            err,
            ChapterError::Store(StoreError::Ref(RefError::NotHead { .. }))
        ),
        "the named adjacency refusal: {err}"
    );
}

// --- (6) determinism: identical inputs ⇒ byte-identical output (D4) ---------------

#[tokio::test]
async fn identical_inputs_produce_byte_identical_output() {
    // Two INDEPENDENT stores, identical seeds, identical canned
    // responses, identical contexts — the whole pipeline output that
    // is LOGICAL (distillate, event, report, prompt body) must be
    // byte-identical. Commit hashes are opaque pointers (§4) and are
    // NOT compared.
    async fn det_run(label: &str) -> (SummaryRecord, ChronicleRecord, CompactionReport, String) {
        let ts = TempStore::new(label);
        let store = ts.create();
        let cid = id("chapter.act.one");
        open_chapter(&store, &cid, 10, "popen", 0).expect("open");
        seed_material(&store);
        let (client, transport) = sum_client(vec![digest("distillate DET")]);
        let mut ctx = CompactionContext::new(&store, "pd", 20);
        let outcome = close_chapter_pipeline(&store, &cid, 20, "pclose", 1, &client, &mut ctx)
            .await
            .expect("pipeline");
        assert_eq!(outcome.report.distilled, 1);
        let mut rows = tier3_rows(&store);
        assert_eq!(rows.len(), 1);
        let mut events = chapter_events(&store, "chapter.close");
        assert_eq!(events.len(), 1);
        let body = transport.requests().remove(0).body;
        (rows.remove(0), events.remove(0), outcome.report, body)
    }

    let (stored_a, event_a, report_a, body_a) = det_run("det-a").await;
    let (stored_b, event_b, report_b, body_b) = det_run("det-b").await;

    assert_eq!(body_a, body_b, "byte-identical model prompt");
    assert_eq!(stored_a, stored_b, "byte-identical stored distillate");
    assert_eq!(event_a, event_b, "byte-identical close event");
    assert_eq!(report_a, report_b, "byte-identical report");
    assert_eq!(
        stored_a.content_hash,
        content_hash_of(&stored_a.content),
        "hash matches content"
    );
}
