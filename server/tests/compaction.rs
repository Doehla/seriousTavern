//! Integration tests for the §6.5 compaction/tier machinery (task 0009-T6).
//!
//! Pins the brief's test plan: (1) trigger conditions — 1→2 only on
//! scene/arc boundary or day-rollover, 2→3 only on the volume threshold,
//! neutral context ⇒ Ok(None); (2) supersede-never-delete across
//! transitions (lower-tier rows survive; provenance drills to tier 0);
//! (3) summary_id grammar ({pass_id}#{step_seq}, tests/memory.rs shape);
//! (4) hook wiring — compression_check_tiers has T5's exact fn-pointer
//! type, swapping changes pass behavior, T5 noop unchanged; (5)
//! idempotency (content-hash gate ⇒ re-run = zero writes); (6) atomic
//! failure (model-call failure commits nothing); (7) soul gate (unknown
//! char_id ⇒ named error, no upsert; valid ⇒ upsert; souls never enter
//! summaries). Plus promote_turn_summary (0→1) and watermark semantics.
//! Deterministic (D4): FakeTransport canned responses, fixed day
//! numbers, temp store — never SystemTime.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use serious_tavern::characters::{
    Provenance, create_character, ensure_tables as ensure_characters,
};
use serious_tavern::compaction::{
    ARC_TOPIC_WEIGHT_THRESHOLD, CompactionContext, CompactionError, DISTILL_VOLUME_THRESHOLD,
    apply_soul_update, compact_scene_arc, compression_check_tiers, content_hash_of,
    derive_watermark, distill_scope, promote_turn_summary, summary_id_for, tier2_source_ids,
    valid_summary_id,
};
use serious_tavern::ids::EntityId;
use serious_tavern::llm::{
    EnvFn, FakeTransport, GenParams, LlmClient, LlmConfig, LlmError, Profile, Registry, Role,
    WireFormat,
};
use serious_tavern::memory::{
    SummaryRecord, create_summary, ensure_tables, get_soul, list_summaries, summary_sources,
};
use serious_tavern::recall::{
    CompressionCheck, RecallContext, compression_check_noop, compression_check_stage,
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
            "st-compaction-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        TempStore { path }
    }

    fn create(&self) -> Store {
        let store = Store::create(&self.path).expect("Store::create");
        ensure_tables(&store).expect("memory ensure_tables");
        store
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// --- fixtures -------------------------------------------------------------------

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

/// Client wired to a canned-response transport, summarization role mapped
/// (llm_client.rs/recall.rs pattern; zero network).
fn sum_client(responses: Vec<Value>) -> LlmClient {
    let transport = Arc::new(FakeTransport::new(responses));
    let mut config = LlmConfig::default();
    config
        .profiles
        .insert("s".to_string(), prof("http://x/v1", "sum"));
    config.roles.insert(Role::Summarization, "s".to_string());
    LlmClient::with_env(
        env_from(&[]),
        Arc::new(Registry::new(config).expect("reg")),
        transport,
    )
}

/// Canned chat-completions response carrying `content` (parse_chat shape).
fn digest(content: &str) -> Value {
    json!({"choices": [{"message": {"content": content}}]})
}

/// Seed one summary row (any tier) — check-trigger + driver fixtures.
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

/// Seed a character row (soul-gate fixture; D-5 char_id gate target).
fn seed_character(store: &Store, char_id: &str) {
    ensure_characters(store).expect("characters ensure_tables");
    let id = EntityId::parse(char_id).expect("grammar-valid char id");
    create_character(
        store,
        &id,
        "npc",
        Provenance::Baseline,
        None,
        "Tester",
        &json!({"basics": {"name": "Tester"}}),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
}

/// The tests/memory.rs:562-568 validator — replicated so pin 3 asserts
/// T6's emitted ids against the exact shape T3 pins.
fn derived_summary_id_shape_ok(id: &str) -> bool {
    let mut parts = id.split('#');
    let (Some(pass_id), Some(step_seq), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !pass_id.is_empty() && !step_seq.is_empty()
}

// --- 1. trigger conditions (pin 1) ------------------------------------------------

#[test]
fn check_neutral_context_raises_no_request() {
    let tmp = TempStore::new("neutral");
    let store = tmp.create();
    // Zero tier rows ⇒ nothing to compact.
    let ctx = RecallContext::new(&store, "p1", 10);
    assert!(matches!(compression_check_tiers(&ctx), Ok(None)));
    // Tier-1 material but neutral seams (no scope anchor, empty weights,
    // no watermark ⇒ no rollover reference point) ⇒ still Ok(None).
    seed_summary(&store, "t#0", 1, Some("keep"), 9, &["chron#0"]);
    let ctx = RecallContext::new(&store, "p1", 9);
    assert!(matches!(compression_check_tiers(&ctx), Ok(None)));
}

#[test]
fn check_fires_1_to_2_on_scene_boundary_only() {
    let tmp = TempStore::new("scene");
    let store = tmp.create();
    seed_summary(&store, "t#0", 1, Some("keep"), 9, &["chron#0"]);
    // Scope moved on ⇒ scene boundary fires 1→2 with the pending ids.
    let mut ctx = RecallContext::new(&store, "p1", 9);
    ctx.current_scope = Some("hall".to_string());
    let req = compression_check_tiers(&ctx)
        .expect("check")
        .expect("request");
    assert_eq!(req.target_tier, 2);
    assert_eq!(req.scope.as_deref(), Some("hall"));
    assert_eq!(req.source_ids, ["t#0"]);
    assert_eq!(req.day, 9);
    // Scope matches the row's anchor ⇒ neutral.
    let mut ctx2 = RecallContext::new(&store, "p1", 9);
    ctx2.current_scope = Some("keep".to_string());
    assert!(matches!(compression_check_tiers(&ctx2), Ok(None)));
    // Captured tier-1 (cited by a tier-2 row) ⇒ no pending material.
    seed_summary(&store, "d#0", 2, Some("hall"), 9, &["t#0"]);
    assert!(matches!(compression_check_tiers(&ctx), Ok(None)));
}

#[test]
fn check_fires_1_to_2_on_arc_boundary_weight() {
    let tmp = TempStore::new("arc");
    let store = tmp.create();
    seed_summary(&store, "t#0", 1, None, 9, &["chron#0"]);
    // Tracker topic at/above the threshold ⇒ arc boundary fires.
    let mut ctx = RecallContext::new(&store, "p1", 9);
    ctx.topic_weights
        .insert("clash".to_string(), ARC_TOPIC_WEIGHT_THRESHOLD);
    assert!(matches!(compression_check_tiers(&ctx), Ok(Some(_))));
    // Below threshold (and empty ⇒ neutral) ⇒ no request.
    let mut ctx2 = RecallContext::new(&store, "p1", 9);
    ctx2.topic_weights
        .insert("clash".to_string(), ARC_TOPIC_WEIGHT_THRESHOLD / 2.0);
    assert!(matches!(compression_check_tiers(&ctx2), Ok(None)));
}

#[test]
fn check_fires_1_to_2_on_day_rollover_past_watermark() {
    let tmp = TempStore::new("rollover");
    let store = tmp.create();
    seed_summary(&store, "t#0", 1, None, 4, &["chron#0"]);
    // A tier-2 row sets the derived watermark to day 5 (it does NOT
    // capture t#0 — its sources cite only chronicle ids).
    seed_summary(&store, "d#0", 2, None, 5, &["chron#1"]);
    // Day AT the watermark ⇒ neutral; day PAST it ⇒ rollover fires 1→2.
    let ctx = RecallContext::new(&store, "p1", 5);
    assert!(matches!(compression_check_tiers(&ctx), Ok(None)));
    let ctx = RecallContext::new(&store, "p1", 6);
    let req = compression_check_tiers(&ctx)
        .expect("check")
        .expect("request");
    assert_eq!(req.target_tier, 2);
    assert_eq!(req.source_ids, ["t#0"]);
    assert_eq!(req.day, 6);
}

#[test]
fn check_fires_2_to_3_on_volume_threshold_with_precedence() {
    let tmp = TempStore::new("distill");
    let store = tmp.create();
    for i in 0..DISTILL_VOLUME_THRESHOLD - 1 {
        seed_summary(&store, &format!("d#{i}"), 2, None, 5, &[]);
    }
    // Below the threshold ⇒ no request (no pending tier-1 either).
    let ctx = RecallContext::new(&store, "p1", 6);
    assert!(matches!(compression_check_tiers(&ctx), Ok(None)));
    // Threshold reached ⇒ 2→3 request carrying every tier-2 id, sorted.
    seed_summary(
        &store,
        &format!("d#{}", DISTILL_VOLUME_THRESHOLD - 1),
        2,
        None,
        5,
        &[],
    );
    let ctx = RecallContext::new(&store, "p1", 6);
    let req = compression_check_tiers(&ctx)
        .expect("check")
        .expect("request");
    assert_eq!(req.target_tier, 3);
    assert_eq!(req.scope, None);
    assert_eq!(req.source_ids, ["d#0", "d#1", "d#2", "d#3"]);
    // Precedence: 2→3 wins even with pending tier-1 + scene boundary.
    seed_summary(&store, "t#9", 1, Some("old"), 6, &["chron#9"]);
    let mut ctx2 = RecallContext::new(&store, "p1", 7);
    ctx2.current_scope = Some("new".to_string());
    let req2 = compression_check_tiers(&ctx2)
        .expect("check")
        .expect("request");
    assert_eq!(req2.target_tier, 3);
}

// --- 2. supersede-never-delete (pin 2; AC6) --------------------------------------

#[tokio::test]
async fn supersede_never_delete_across_transitions() {
    let tmp = TempStore::new("supersede");
    let store = tmp.create();
    seed_summary(&store, "t#0", 1, Some("keep"), 9, &["chron#0", "chron#1"]);
    // 1→2: tier-2 digest; tier-1 row SURVIVES (drill-down stays open).
    let client = sum_client(vec![digest("arc digest")]);
    let mut ctx = CompactionContext::new(&store, "p1", 10);
    ctx.current_scope = Some("keep".to_string());
    let report = compact_scene_arc(&mut ctx, &client).await.expect("1→2");
    assert_eq!(report.digested, 1);
    let rows = list_summaries(&store, None, None).expect("list");
    assert_eq!(rows.iter().filter(|r| r.tier == 1).count(), 1);
    let tier2 = rows.iter().find(|r| r.tier == 2).expect("tier-2 row");
    assert_eq!(tier2.summary_id, "p1#0");
    assert_eq!(tier2.content, "arc digest");
    assert_eq!(tier2.scope.as_deref(), Some("keep"));
    // Tier-2 provenance = tier-1 ids + the chronicle ids they cite.
    assert_eq!(tier2.source_ids, ["t#0", "chron#0", "chron#1"]);
    let sources = summary_sources(&store, "p1#0").expect("sources");
    assert!(sources.contains(&"chron#0".to_string()));
    assert!(sources.contains(&"t#0".to_string()));
    // 2→3: tier-3 snapshot cites tier-2 ids; tiers 1 AND 2 still listed.
    let client = sum_client(vec![digest("snapshot")]);
    let mut ctx = CompactionContext::new(&store, "p2", 11);
    let report = distill_scope(&mut ctx, &client, None).await.expect("2→3");
    assert_eq!(report.distilled, 1);
    let rows = list_summaries(&store, None, None).expect("list");
    assert_eq!(rows.iter().filter(|r| r.tier == 1).count(), 1);
    assert_eq!(rows.iter().filter(|r| r.tier == 2).count(), 1);
    let tier3 = rows.iter().find(|r| r.tier == 3).expect("tier-3 row");
    assert_eq!(tier3.summary_id, "p2#0");
    assert_eq!(tier3.source_ids, ["p1#0"]);
    assert_eq!(tier3.scope, None);
    assert_eq!(tier3.day, 11);
}

// --- 3. summary_id grammar (pin 3) ------------------------------------------------

#[test]
fn emitted_summary_ids_match_the_pinned_grammar() {
    // The validator itself (tests/memory.rs:562-568 shape).
    assert!(derived_summary_id_shape_ok("pass-1#3"));
    assert!(!derived_summary_id_shape_ok("pass-1"));
    assert!(!derived_summary_id_shape_ok("#3"));
    assert!(!derived_summary_id_shape_ok("pass-1#"));
    assert!(!derived_summary_id_shape_ok("a#1#2"));
    // T6's own validator agrees; the allocator emits the exact shape.
    assert!(valid_summary_id("pass-1#3"));
    assert!(!valid_summary_id("pass-1"));
    assert_eq!(summary_id_for("pass-1", 3), "pass-1#3");
}

#[tokio::test]
async fn promoted_ids_pass_the_grammar_validator() {
    let tmp = TempStore::new("grammar");
    let store = tmp.create();
    let mut ctx = CompactionContext::new(&store, "p1", 9);
    promote_turn_summary(&mut ctx, "s0", &["chron#0".to_string()])
        .await
        .expect("promote 0");
    promote_turn_summary(&mut ctx, "s1", &["chron#1".to_string()])
        .await
        .expect("promote 1");
    let rows = list_summaries(&store, Some(1), None).expect("list");
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert!(derived_summary_id_shape_ok(&row.summary_id));
    }
    // Allocator advances per row committed this run (D-4 step_seq).
    assert_eq!(rows[0].summary_id, "p1#0");
    assert_eq!(rows[1].summary_id, "p1#1");
}

// --- 4. hook wiring (pin 4) --------------------------------------------------------

#[test]
fn hook_is_bare_fn_pointer_and_swapping_changes_behavior() {
    // T5's exact fn-pointer type — a plain fn item coerces (no captures,
    // StageFn constraint; recall.rs:511-540 pattern).
    let hook: CompressionCheck = compression_check_tiers;
    let tmp = TempStore::new("hook");
    let store = tmp.create();
    seed_summary(&store, "t#0", 1, Some("keep"), 9, &["chron#0"]);
    let mut ctx = RecallContext::new(&store, "p1", 9);
    ctx.current_scope = Some("hall".to_string());
    // Trigger state present: the swapped-in hook raises a request…
    assert!(matches!(hook(&ctx), Ok(Some(_))));
    // …while T5's noop still parks None (unchanged).
    assert!(matches!(compression_check_noop(&ctx), Ok(None)));
    // The stage adapter runs the context's hook and parks the request.
    ctx.compression_check = compression_check_tiers;
    let (out, effects) = compression_check_stage(&ctx).expect("stage");
    assert!(effects.is_empty());
    let req = out.compression_request.expect("parked request");
    assert_eq!(req.target_tier, 2);
    assert_eq!(req.source_ids, ["t#0"]);
    // Default context (noop hook) parks None even with trigger state.
    let ctx_noop = RecallContext::new(&store, "p1", 9);
    let (out2, _) = compression_check_stage(&ctx_noop).expect("stage");
    assert!(out2.compression_request.is_none());
}

// --- 5. idempotency (pin 5; D-4) ---------------------------------------------------

#[tokio::test]
async fn promote_turn_summary_gates_and_supersedes() {
    let tmp = TempStore::new("promote");
    let store = tmp.create();
    let mut ctx = CompactionContext::new(&store, "p1", 9);
    ctx.current_scope = Some("keep".to_string());
    // Empty provenance ⇒ named refusal (tier-1 sources are mandatory).
    let err = promote_turn_summary(&mut ctx, "text", &[])
        .await
        .expect_err("empty sources");
    assert!(matches!(err, CompactionError::InvalidPlan { .. }));
    // Promote: tier-1 row, verbatim text, chronicle sources, injected day.
    let report = promote_turn_summary(
        &mut ctx,
        "turn text",
        &["chron#0".to_string(), "chron#1".to_string()],
    )
    .await
    .expect("promote");
    assert_eq!(report.promoted, 1);
    let rows = list_summaries(&store, Some(1), None).expect("list");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].summary_id, "p1#0");
    assert_eq!(rows[0].content, "turn text");
    assert_eq!(rows[0].content_hash, content_hash_of("turn text"));
    assert_eq!(rows[0].source_ids, ["chron#0", "chron#1"]);
    assert_eq!(rows[0].day, 9);
    assert_eq!(rows[0].scope.as_deref(), Some("keep"));
    // 0→1 never moves the watermark (tier-1 rows are the material).
    assert_eq!(report.watermark_after, None);
    assert_eq!(ctx.watermark_day, None);
    // D-4 gate: same pass id (fresh allocator) + unchanged content ⇒
    // skipped, zero writes.
    let mut ctx2 = CompactionContext::new(&store, "p1", 9);
    let report = promote_turn_summary(
        &mut ctx2,
        "turn text",
        &["chron#0".to_string(), "chron#1".to_string()],
    )
    .await
    .expect("re-promote");
    assert_eq!(report.skipped, 1);
    assert_eq!(
        list_summaries(&store, Some(1), None).expect("list").len(),
        1
    );
    // Changed content under the SAME id ⇒ supersedes the row (still 1).
    let mut ctx3 = CompactionContext::new(&store, "p1", 9);
    let report = promote_turn_summary(
        &mut ctx3,
        "edited text",
        &["chron#0".to_string(), "chron#1".to_string()],
    )
    .await
    .expect("promote changed");
    assert_eq!(report.promoted, 1);
    let rows = list_summaries(&store, Some(1), None).expect("list");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].summary_id, "p1#0");
    assert_eq!(rows[0].content, "edited text");
}

#[tokio::test]
async fn compact_scene_arc_idempotent_and_watermark_advancing() {
    let tmp = TempStore::new("compact-idem");
    let store = tmp.create();
    seed_summary(&store, "t#0", 1, Some("keep"), 9, &["chron#0"]);
    // Run 1: digest commits, watermark advances to the pass-injected day.
    let client = sum_client(vec![digest("digest v1")]);
    let mut ctx = CompactionContext::new(&store, "p1", 10);
    let report = compact_scene_arc(&mut ctx, &client).await.expect("1→2");
    assert_eq!(report.digested, 1);
    assert_eq!(report.watermark_after, Some(10));
    assert_eq!(ctx.watermark_day, Some(10));
    // Run 2 (same pass id, fresh allocator): the tier-1 material is now
    // CAPTURED by p1#0's source_ids ⇒ zero writes (supersede-never-delete
    // keeps t#0; the digest is simply no longer pending).
    let client = sum_client(vec![digest("digest v1")]);
    let mut ctx2 = CompactionContext::new(&store, "p1", 10);
    let report = compact_scene_arc(&mut ctx2, &client).await.expect("re-run");
    assert_eq!(report.digested, 0);
    assert_eq!(report.skipped, 0);
    let rows = list_summaries(&store, None, None).expect("list");
    assert_eq!(rows.iter().filter(|r| r.tier == 2).count(), 1);
    assert_eq!(rows.iter().filter(|r| r.tier == 1).count(), 1);
    // The content-hash gate (D-4) fires for PARTIAL state: a stored
    // tier-2 row at the derived id + still-uncaptured tier-1 material +
    // unchanged model output ⇒ skipped, zero writes. (The canned model
    // output equals the seed row's content, so the hashes match.)
    let tmp2 = TempStore::new("compact-gate");
    let store2 = tmp2.create();
    seed_summary(&store2, "t#0", 1, Some("keep"), 9, &["chron#0"]);
    seed_summary(&store2, "p1#0", 2, None, 10, &["chron#9"]); // does NOT cite t#0
    let client = sum_client(vec![digest("summary p1#0")]);
    let mut ctx3 = CompactionContext::new(&store2, "p1", 10);
    let report = compact_scene_arc(&mut ctx3, &client).await.expect("gate");
    assert_eq!(report.skipped, 1);
    assert_eq!(report.digested, 0);
    let rows = list_summaries(&store2, None, None).expect("list");
    assert_eq!(rows.iter().filter(|r| r.tier == 2).count(), 1);
    let tier2 = rows.iter().find(|r| r.tier == 2).expect("tier-2");
    assert_eq!(tier2.content, "summary p1#0"); // untouched seed content
    assert_eq!(tier2.source_ids, ["chron#9"]);
}

// --- 6. atomic failure (pin 6) ------------------------------------------------------

#[tokio::test]
async fn model_failure_commits_nothing_and_leaves_lower_tiers_intact() {
    let tmp = TempStore::new("atomic");
    let store = tmp.create();
    seed_summary(&store, "t#0", 1, Some("keep"), 9, &["chron#0"]);
    // d#0 does NOT cite t#0 ⇒ t#0 stays UNCAPPED material for the 1→2 run.
    seed_summary(&store, "d#0", 2, None, 9, &["chron#9"]);
    // Exhausted FakeTransport ⇒ transport failure, wrapped in the role's
    // candidate-chain error, surfaced as a named ModelCall refusal.
    let client = sum_client(vec![]);
    let mut ctx = CompactionContext::new(&store, "p1", 10);
    let err = compact_scene_arc(&mut ctx, &client)
        .await
        .expect_err("1→2 fails");
    assert!(matches!(
        err,
        CompactionError::ModelCall(LlmError::AllCandidatesFailed { ref last, .. })
            if matches!(last.as_ref(), LlmError::Transport(_))
    ));
    // Nothing committed: no tier-3 row; tier-1/tier-2 intact.
    let rows = list_summaries(&store, None, None).expect("list");
    assert_eq!(rows.iter().filter(|r| r.tier == 1).count(), 1);
    assert_eq!(rows.iter().filter(|r| r.tier == 2).count(), 1);
    assert_eq!(rows.iter().filter(|r| r.tier == 3).count(), 0);
    // 2→3 fails the same way — model call precedes every write.
    let err = distill_scope(&mut ctx, &client, None)
        .await
        .expect_err("2→3 fails");
    assert!(matches!(
        err,
        CompactionError::ModelCall(LlmError::AllCandidatesFailed { ref last, .. })
            if matches!(last.as_ref(), LlmError::Transport(_))
    ));
    let rows = list_summaries(&store, None, None).expect("list");
    assert_eq!(rows.iter().filter(|r| r.tier == 3).count(), 0);
    assert_eq!(rows.iter().filter(|r| r.tier == 2).count(), 1);
    // Empty material is a graceful no-op (no model call, zero writes).
    let client = sum_client(vec![]);
    let mut ctx2 = CompactionContext::new(&store, "p2", 11);
    let report = distill_scope(&mut ctx2, &client, Some("nowhere"))
        .await
        .expect("no-op");
    assert_eq!(report.distilled, 0);
    assert_eq!(report.watermark_after, Some(9));
}

#[tokio::test]
async fn distill_scope_idempotent_and_scope_filtered() {
    let tmp = TempStore::new("distill-idem");
    let store = tmp.create();
    seed_summary(&store, "da#0", 2, Some("a"), 9, &["t#0"]);
    seed_summary(&store, "db#0", 2, Some("b"), 9, &["t#1"]);
    // Scope filter: only tier-2 rows anchored at "a" are material.
    let client = sum_client(vec![digest("snapshot a")]);
    let mut ctx = CompactionContext::new(&store, "p1", 10);
    let report = distill_scope(&mut ctx, &client, Some("a"))
        .await
        .expect("2→3");
    assert_eq!(report.distilled, 1);
    assert_eq!(report.watermark_after, Some(10));
    let tier3 = list_summaries(&store, Some(3), None)
        .expect("list")
        .remove(0);
    assert_eq!(tier3.summary_id, "p1#0");
    assert_eq!(tier3.source_ids, ["da#0"]); // db#0 excluded by scope
    // Re-run (same pass id, fresh allocator): tier-2 rows SURVIVE the
    // snapshot (supersede-never-delete) ⇒ same id + same model output
    // ⇒ content-hash gate ⇒ skipped, zero writes.
    let client = sum_client(vec![digest("snapshot a")]);
    let mut ctx2 = CompactionContext::new(&store, "p1", 10);
    let report = distill_scope(&mut ctx2, &client, Some("a"))
        .await
        .expect("re-run");
    assert_eq!(report.skipped, 1);
    assert_eq!(
        list_summaries(&store, Some(3), None).expect("list").len(),
        1
    );
    assert_eq!(
        list_summaries(&store, Some(2), None).expect("list").len(),
        2
    );
}

// --- 7. soul gate (pin 7; D-5) ------------------------------------------------------

#[test]
fn soul_update_gates_on_char_id_existence() {
    let tmp = TempStore::new("soul");
    let store = tmp.create();
    seed_character(&store, "char.npc.tester");
    let mut ctx = CompactionContext::new(&store, "p1", 9);
    // Grammar-invalid char_id ⇒ named InvalidPlan refusal (no lookup).
    let err = apply_soul_update(&mut ctx, "not-an-id", json!({})).expect_err("bad grammar");
    assert!(matches!(err, CompactionError::InvalidPlan { .. }));
    // Grammar-valid but ABSENT character ⇒ named UnknownCharacter,
    // NO upsert (the T3-deferred write-time gate; A4 existence-only).
    let err = apply_soul_update(&mut ctx, "char.npc.ghost", json!({"mood": "grim"}))
        .expect_err("absent char");
    assert!(matches!(
        err,
        CompactionError::UnknownCharacter { ref char_id } if char_id == "char.npc.ghost"
    ));
    assert!(
        get_soul(&store, "char.npc.ghost")
            .expect("get_soul")
            .is_none()
    );
    // Valid char_id ⇒ wholesale upsert (never cell-wise).
    let payload = json!({"mood": "grim", "notes": ["owes a debt"]});
    let report =
        apply_soul_update(&mut ctx, "char.npc.tester", payload.clone()).expect("soul upsert");
    assert_eq!(report.souls_updated, 1);
    let soul = get_soul(&store, "char.npc.tester")
        .expect("get_soul")
        .expect("soul");
    assert_eq!(soul.payload, payload);
    assert_eq!(soul.updated_day, 9);
    assert_eq!(
        soul.content_hash,
        content_hash_of(&serde_json::to_string(&payload).unwrap())
    );
    // D-4 gate: unchanged payload under the same char_id ⇒ skipped.
    let report = apply_soul_update(&mut ctx, "char.npc.tester", payload).expect("re-run");
    assert_eq!(report.skipped, 1);
    assert_eq!(report.souls_updated, 0);
    // Souls stay OUT of the summaries table (§6.5:1291-95 exemption).
    assert!(list_summaries(&store, None, None).expect("list").is_empty());
}

// --- watermark + pure cores (A3; D-3) ------------------------------------------------

#[test]
fn watermark_derives_from_tier2_rows_only() {
    let tmp = TempStore::new("watermark");
    let store = tmp.create();
    assert_eq!(derive_watermark(&[]), None);
    seed_summary(&store, "t#0", 1, None, 7, &[]);
    // Tier-1 rows do NOT set the watermark (they are the material).
    assert_eq!(
        derive_watermark(&list_summaries(&store, None, None).unwrap()),
        None
    );
    seed_summary(&store, "d#0", 2, None, 4, &[]);
    seed_summary(&store, "d#1", 2, None, 6, &[]);
    seed_summary(&store, "x#0", 3, None, 3, &[]);
    // Watermark = MAX day over tier≥2 rows: tier-2 day 6 wins over
    // tier-2 day 4; tier-1 day 7 is ignored; the tier-3 day 3 does not
    // lower it (tier 3 IS ≥2).
    let rows = list_summaries(&store, None, None).unwrap();
    assert_eq!(derive_watermark(&rows), Some(6));
}

#[test]
fn tier2_source_ids_chains_tier1_with_cited_chronicles() {
    // D-3: tier-2 provenance = consumed tier-1 ids FIRST, then the
    // chronicle ids those tier-1 rows cite (their own source_ids),
    // first-appearance order, deduped.
    let tier1 = vec![
        seed_row("t#0", 1, &["chron#0", "chron#1"]),
        seed_row("t#1", 1, &["chron#1", "chron#2"]),
    ];
    assert_eq!(
        tier2_source_ids(&tier1),
        ["t#0", "t#1", "chron#0", "chron#1", "chron#2"]
    );
    // Empty material ⇒ empty chain.
    assert!(tier2_source_ids(&[]).is_empty());
}

/// Build an in-memory SummaryRecord for the pure-core fixtures.
fn seed_row(id: &str, tier: i64, sources: &[&str]) -> SummaryRecord {
    let content = format!("summary {id}");
    SummaryRecord {
        summary_id: id.to_string(),
        tier,
        scope: None,
        content: content.clone(),
        content_hash: content_hash_of(&content),
        source_ids: sources.iter().map(|s| (*s).to_string()).collect(),
        day: 1,
    }
}
