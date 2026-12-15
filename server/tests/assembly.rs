//! Integration tests for the §6.6 layered context assembly
//! (task 0009-T7).
//!
//! Pins the brief's test plan: (1) layer order L1→L2→L3 with
//! PreHistory→transcript→PostHistory layout; (2) verbatim tracker +
//! authoritative state, never dropped even under tight budget; (3)
//! visibility — untagged inputs pass through for any audience (A6);
//! (4) drop order L3→L2→L1, lowest-salience first, whole items only,
//! deterministic tie-breaks; (5) tracker handoff verbatim, `None` ⇒
//! absent; (6) tier snapshot — tier 2/3 in L2 via get_summaries, tier 1
//! excluded, scope narrows (obligation 2); (7) manifest — per
//! layer/block, `token_estimate == estimate_tokens`, `layer != 0`,
//! source ids, dropped flags, slot-fill overflow recorded never
//! truncated (A7); (8) determinism — same inputs ⇒ identical output.
//! Plus the A2 budget derivation, the T5 compression hook swap
//! (obligation 3), and the §9 stage adapter. Deterministic: fixed
//! corpora, pass-injected days — no clock/network/model calls (D-5).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::assembly::{
    ASSEMBLE_STAGE, AssembledPrompt, AssemblyContext, AssemblyError, AssemblyInputs,
    AuthoritativeItem, Layer, LayeredInput, RecallItem, assemble, assemble_for_turn, assemble_pass,
    layer_budgets, slot_layer, total_budget,
};
use serious_tavern::campaign::sha256_hex;
use serious_tavern::compaction::compression_check_tiers;
use serious_tavern::flow::{self, FlowError, Outcome};
use serious_tavern::llm::config::Role;
use serious_tavern::memory::{self, SummaryRecord, UnitKind};
use serious_tavern::pipeline::{QueuedTracker, SceneTracker, Topics, TrackerCharacter};
use serious_tavern::prompt_config::{
    self, Block, InjectionPosition, PromptTemplate, SimulationBudget, estimate_tokens,
};
use serious_tavern::recall::{CompressionCheck, RecallContext, compression_check_noop};
use serious_tavern::store::Store;
use serious_tavern::store::executor::DoltStoreExecutor;
use serious_tavern::visibility::Visibility;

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
            "st-assembly-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        TempStore { path }
    }

    fn create(&self) -> Store {
        let store = Store::create(&self.path).expect("Store::create");
        memory::ensure_tables(&store).expect("memory ensure_tables");
        prompt_config::ensure_tables(&store).expect("prompt_config ensure_tables");
        store
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// --- fixtures -------------------------------------------------------------------

/// Seed one summary row (tier fixture; content_hash = sha256 of content,
/// the T3/T6 convention).
fn seed_summary(
    store: &Store,
    id: &str,
    tier: i64,
    scope: Option<&str>,
    day: i64,
    sources: &[&str],
) {
    let content = format!("summary {id}");
    memory::create_summary(
        store,
        &SummaryRecord {
            summary_id: id.to_string(),
            tier,
            scope: scope.map(str::to_string),
            content: content.clone(),
            content_hash: sha256_hex(content.as_bytes()),
            source_ids: sources.iter().map(|s| (*s).to_string()).collect(),
            day,
        },
    )
    .expect("seed summary");
}

/// Fixed tracker handoff (T4 seam fixture, A2 0009:499): serialized
/// verbatim into L3 — every field fixed, no clock.
fn tracker() -> QueuedTracker {
    QueuedTracker {
        pass_id: "pass-1".to_string(),
        day: 6,
        tracker: SceneTracker {
            time: "19:04:00; 06/12/2026 (Rustsfall)".to_string(),
            location: "the Rusty Wyvern tavern".to_string(),
            weather: "clear, cool".to_string(),
            topics: Topics {
                primary_topic: "heist".to_string(),
                emotional_tone: "wary".to_string(),
                interaction_theme: "negotiation".to_string(),
            },
            characters: vec![TrackerCharacter {
                name: "Mira".to_string(),
                outfit: "grey cloak".to_string(),
                posture_and_interaction: "ordering ale".to_string(),
            }],
        },
    }
}

/// Base inputs for the default narration template (slots `rules` +
/// `pc_state` pre-filled). Extra slot values are inert for templates
/// that don't declare them.
fn inputs() -> AssemblyInputs {
    let mut slot_values = BTreeMap::new();
    slot_values.insert("rules".to_string(), "rule-text".to_string());
    slot_values.insert("pc_state".to_string(), "state-text".to_string());
    AssemblyInputs {
        config_name: "narration".to_string(),
        role: Role::Narration,
        // Default audience = Gm (A6 pins w/ fixture): sees everything.
        audience: Visibility::Gm,
        day: 7,
        scope: None,
        slot_values,
        queued_tracker: None,
        authoritative: Vec::new(),
        recall_items: Vec::new(),
    }
}

/// One block fixture (terse constructor — defaults mirror defaults.rs).
fn blk(id: &str, pos: InjectionPosition, slot: &str, text: &str, budget: u32) -> Block {
    Block {
        id: id.to_string(),
        position: pos,
        slot: slot.to_string(),
        text: text.to_string(),
        budget_tokens: budget,
    }
}

/// Custom template fixture for pure-core tests (content_hash is
/// inspection identity only — any deterministic value works).
fn tpl(name: &str, slots: &[&str], blocks: Vec<Block>) -> PromptTemplate {
    PromptTemplate {
        config_name: name.to_string(),
        role: Role::Narration,
        slots: slots.iter().map(|s| (*s).to_string()).collect(),
        blocks,
        profile: None,
        simulation_budget: SimulationBudget::default(),
        content_hash: sha256_hex(name.as_bytes()),
    }
}

/// Rebuild a drop-fixture template with explicit block budgets: block 0
/// (the L3 `pc_state` block) gets `l3_budget`; the two L1 blocks split
/// `l1_total` exactly, so the derived global budget (`total_budget`) is
/// `l3_budget + l1_total` — each scenario sizes that sum to its exact
/// budget-fit stop point.
fn tpl_with_budgets(template: &PromptTemplate, l3_budget: u32, l1_total: u32) -> PromptTemplate {
    let mut tpl = template.clone();
    let half = l1_total / 2;
    tpl.blocks[0].budget_tokens = l3_budget;
    tpl.blocks[1].budget_tokens = half;
    tpl.blocks[2].budget_tokens = l1_total - half;
    tpl
}

/// One recall item fixture.
fn recall(kind: UnitKind, id: &str, score: f64) -> RecallItem {
    RecallItem {
        unit_kind: kind,
        id: id.to_string(),
        score,
        provenance: vec![format!("prov-{id}")],
    }
}

/// One authoritative item fixture.
fn auth(id: &str, text: &str) -> AuthoritativeItem {
    AuthoritativeItem {
        id: id.to_string(),
        text: text.to_string(),
    }
}

/// Section text lookup by layer.
fn section(prompt: &AssembledPrompt, layer: Layer) -> &str {
    prompt
        .sections
        .iter()
        .find(|s| s.layer == layer)
        .unwrap_or_else(|| panic!("missing section for layer {layer:?}"))
        .text
        .as_str()
}

/// SummaryRecord fixture (pure-core L2 input).
fn summary(id: &str, tier: i64, content: &str, sources: &[&str]) -> SummaryRecord {
    SummaryRecord {
        summary_id: id.to_string(),
        tier,
        scope: None,
        content: content.to_string(),
        content_hash: sha256_hex(content.as_bytes()),
        source_ids: sources.iter().map(|s| (*s).to_string()).collect(),
        day: 5,
    }
}

// --- pin 1: layer order + injection layout (gs:1299-1300,:1157-1159) ---------------

#[test]
fn layer_order_l1_l2_l3_and_pre_before_post_history() {
    // Two L1 blocks (rules PreHistory, lore PostHistory) pin the
    // PreHistory → PostHistory layout WITHIN a layer; the pc_state
    // block pins L3. L2 is data-sourced (summary + recall ref).
    let template = tpl(
        "layered",
        &["rules", "pc_state", "lore"],
        vec![
            blk(
                "core",
                InjectionPosition::PreHistory,
                "rules",
                "A:{rules}",
                100,
            ),
            blk(
                "lore-block",
                InjectionPosition::PostHistoryFinalInstructions,
                "lore",
                "C:{lore}",
                100,
            ),
            blk(
                "final",
                InjectionPosition::PostHistoryFinalInstructions,
                "pc_state",
                "B:{pc_state}",
                100,
            ),
        ],
    );
    let mut inp = inputs();
    inp.slot_values
        .insert("lore".to_string(), "lore-text".to_string());
    inp.queued_tracker = Some(tracker());
    inp.authoritative = vec![auth("pc-1", "PC state verbatim")];
    inp.recall_items = vec![recall(UnitKind::Lore, "lore-1", 0.5)];

    let prompt = assemble(&LayeredInput {
        template,
        inputs: inp,
        summaries: vec![summary("p2#0", 2, "sum-content", &["chron#0"])],
    })
    .expect("assemble");

    // Layer sections: all three present, stable-top → ephemeral-bottom.
    assert_eq!(prompt.sections.len(), 3);
    assert_eq!(prompt.sections[0].layer, Layer::StableRules);
    assert_eq!(prompt.sections[1].layer, Layer::MemorySnapshot);
    assert_eq!(prompt.sections[2].layer, Layer::PerTurnState);

    // L1: slots filled; PreHistory block before PostHistory block.
    assert_eq!(
        section(&prompt, Layer::StableRules),
        "A:rule-text\nC:lore-text"
    );
    // L2: summaries (read order) then recall refs (`kind:id`).
    assert_eq!(
        section(&prompt, Layer::MemorySnapshot),
        "sum-content\nlore:lore-1"
    );
    // L3: PostHistory block, then tracker handoff, then authoritative —
    // each verbatim on its own line.
    let json = serde_json::to_string(&tracker()).expect("serialize tracker");
    assert_eq!(
        section(&prompt, Layer::PerTurnState),
        format!("B:state-text\n{json}\nPC state verbatim")
    );
}

// --- pin 5: tracker handoff (A2 0009:499/:543) -------------------------------------

#[test]
fn tracker_verbatim_in_l3_and_absent_when_none() {
    // Minimal fixture: one L1 block carries the derived budget, sized
    // above the never-droppable L3 state (tracker JSON) so the fit
    // never trips BudgetUnfittable (gs:1314-1315).
    let template = tpl(
        "minimal",
        &["rules"],
        vec![blk(
            "core",
            InjectionPosition::PreHistory,
            "rules",
            "R:{rules}",
            512,
        )],
    );

    // Turn 1 (`None`): absent — L3 empty, no tracker trace anywhere.
    let turn1 = assemble(&LayeredInput {
        template: template.clone(),
        inputs: inputs(),
        summaries: Vec::new(),
    })
    .expect("turn-1 assemble");
    assert_eq!(section(&turn1, Layer::PerTurnState), "");
    assert!(!section(&turn1, Layer::PerTurnState).contains("pass-1"));

    // Handoff turn (`Some`): verbatim in L3, byte-identical.
    let qt = tracker();
    let json = serde_json::to_string(&qt).expect("serialize tracker");
    let mut inp = inputs();
    inp.queued_tracker = Some(qt);
    let turn2 = assemble(&LayeredInput {
        template: template.clone(),
        inputs: inp,
        summaries: Vec::new(),
    })
    .expect("turn-2 assemble");
    assert_eq!(section(&turn2, Layer::PerTurnState), json);

    // Automatic slot source: a declared `scene_tracker` slot fills from
    // the queued tracker's verbatim JSON when unset (D-2).
    let mut inp3 = inputs();
    inp3.queued_tracker = Some(tracker());
    let filled = assemble(&LayeredInput {
        template: tpl(
            "tracker-slot",
            &["scene_tracker"],
            vec![blk(
                "t",
                InjectionPosition::PreHistory,
                "scene_tracker",
                "T:{scene_tracker}",
                4096,
            )],
        ),
        inputs: inp3,
        summaries: Vec::new(),
    })
    .expect("slot-fill assemble");
    assert!(section(&filled, Layer::PerTurnState).contains(&json));
}

// --- pin 2: verbatim state, never dropped even under tight budget ------------------

#[test]
fn tracker_and_authoritative_verbatim_never_dropped() {
    // Tight fit: the two blocks overflow (huge slot fills) and L2 data
    // exists to drop, but the block budgets are sized so the
    // never-droppable L3 state alone fits — everything droppable goes,
    // tracker + authoritative survive byte-identical (gs:1314-1315).
    let qt = tracker();
    let json = serde_json::to_string(&qt).expect("serialize tracker");
    let json_tokens = estimate_tokens(&json);
    let auth_text = "PC state verbatim";
    let auth_tokens = estimate_tokens(auth_text);

    let template = tpl(
        "tight",
        &["rules", "pc_state"],
        vec![
            blk(
                "core",
                InjectionPosition::PreHistory,
                "rules",
                "X:{rules}",
                json_tokens + 4,
            ),
            blk(
                "final",
                InjectionPosition::PostHistoryFinalInstructions,
                "pc_state",
                "Y:{pc_state}",
                auth_tokens + 4,
            ),
        ],
    );
    let mut inp = inputs();
    inp.slot_values.insert("rules".to_string(), "x".repeat(400));
    inp.slot_values
        .insert("pc_state".to_string(), "y".repeat(400));
    inp.queued_tracker = Some(qt);
    inp.authoritative = vec![auth("pc-1", auth_text)];
    inp.recall_items = vec![recall(UnitKind::Lore, "lore-1", 0.5)];

    let prompt = assemble(&LayeredInput {
        template,
        inputs: inp,
        summaries: vec![summary("p2#0", 2, &"s".repeat(200), &["chron#0"])],
    })
    .expect("assemble");

    // L3 survives EXACTLY: tracker JSON + authoritative, verbatim.
    assert_eq!(
        section(&prompt, Layer::PerTurnState),
        format!("{json}\n{auth_text}")
    );
    assert!(section(&prompt, Layer::StableRules).is_empty());
    assert!(section(&prompt, Layer::MemorySnapshot).is_empty());

    // Manifest: dropped items stay listed (A7/D-3); the never-droppable
    // items carry `dropped: false`.
    let dropped: Vec<&bool> = prompt
        .manifest
        .data_items
        .iter()
        .map(|d| &d.dropped)
        .collect();
    // Send order: summary, recall, tracker, authoritative.
    assert_eq!(dropped, vec![&true, &true, &false, &false]);
}

#[test]
fn slot_unfilled_and_unfittable_are_named_errors() {
    // Declared slot with no value (and no automatic source) ⇒ refusal.
    let err = assemble(&LayeredInput {
        template: tpl(
            "unfilled",
            &["lore"],
            vec![blk(
                "l",
                InjectionPosition::PreHistory,
                "lore",
                "L:{lore}",
                10,
            )],
        ),
        inputs: inputs(),
        summaries: Vec::new(),
    })
    .expect_err("unfilled slot must fail");
    match &err {
        AssemblyError::SlotUnfilled { slot } => assert_eq!(slot, "lore"),
        other => panic!("wrong error: {other:?}"),
    }

    // Droppables exhausted and the never-droppable state alone exceeds
    // the derived budget ⇒ BudgetUnfittable (named layer + numbers).
    let template = tpl(
        "unfittable",
        &["rules", "pc_state"],
        vec![
            blk("core", InjectionPosition::PreHistory, "rules", "X", 1),
            blk(
                "final",
                InjectionPosition::PostHistoryFinalInstructions,
                "pc_state",
                "Y",
                1,
            ),
        ],
    );
    let mut inp = inputs();
    inp.queued_tracker = Some(tracker());
    inp.authoritative = vec![auth("pc-1", &"p".repeat(400))];
    let err = assemble(&LayeredInput {
        template,
        inputs: inp,
        summaries: Vec::new(),
    })
    .expect_err("unfittable budget must fail");
    match err {
        AssemblyError::BudgetUnfittable {
            layer,
            required,
            budget,
        } => {
            assert_eq!(layer, Layer::PerTurnState);
            assert_eq!(budget, 2);
            assert!(
                required > budget,
                "required {required} must breach {budget}"
            );
        }
        other => panic!("wrong error: {other:?}"),
    }
}

// --- pin 4: drop order (gs:1300-1302,:1318-1320) ------------------------------------

/// One drop-order fixture: L3 block (overflows), two summaries (20
/// tokens each), one recall ref (3), two L1 blocks. Returns the
/// template, inputs, and computed token sizes so each scenario can size
/// the block budgets to its exact stop point.
fn drop_fixture() -> (PromptTemplate, AssemblyInputs, u32, u32, u32) {
    let template = tpl(
        "drops",
        &["pc_state", "rules", "lore"],
        vec![
            blk(
                "b3",
                InjectionPosition::PostHistoryFinalInstructions,
                "pc_state",
                "Z:{pc_state}",
                0,
            ),
            blk(
                "b1a",
                InjectionPosition::PreHistory,
                "rules",
                "R:{rules}",
                0,
            ),
            blk("b1b", InjectionPosition::PreHistory, "lore", "L:{lore}", 0),
        ],
    );
    let mut inp = inputs();
    inp.slot_values
        .insert("pc_state".to_string(), "z".repeat(120));
    inp.slot_values.insert("rules".to_string(), "r".repeat(80));
    inp.slot_values.insert("lore".to_string(), "r".repeat(80));
    inp.recall_items = vec![recall(UnitKind::Lore, "r-low", 0.1)];
    let t3 = estimate_tokens(&format!("Z:{}", "z".repeat(120)));
    let t1 = estimate_tokens(&format!("R:{}", "r".repeat(80)));
    (template, inp, t3, t1, t1)
}

#[test]
fn drop_order_layers_l3_then_l2_then_l1() {
    // Summaries: 20 tokens each ("a"*80 / "b"*80); recall ref 3; the
    // L3 block t3; each L1 block t1. Drop order (fit): b3 (L3), s2, s1
    // (proxy: summary_id desc), r-low, b1b, b1a (proxy: block idx desc).
    let (template, inp, t3, t1, _t1b) = drop_fixture();
    let sum = 20_u32; // "a"*80 / "b"*80 => ceil(80/4)
    let rec = 3_u32; // "lore:r-low" => ceil(10/4)
    let required = t3 + 2 * sum + rec + 2 * t1;
    // required_k = required after k drops, in drop order.
    let req1 = required - t3; // after b3
    let req2 = req1 - sum; // after s2
    let req3 = req2 - sum; // after s1

    // Scenario k=1: budget stops right after the L3 block — L3 drops
    // before L2/L1 (gs:1300-1302: stable rules' budget consumed last).
    let p1 = assemble(&LayeredInput {
        template: tpl_with_budgets(&template, t3, req1 - t3),
        inputs: inp.clone(),
        summaries: vec![
            summary("p2#0", 2, &"a".repeat(80), &["chron#1"]),
            summary("p2#1", 2, &"b".repeat(80), &["chron#2"]),
        ],
    })
    .expect("scenario 1");
    assert!(
        section(&p1, Layer::PerTurnState).is_empty(),
        "L3 block dropped"
    );
    assert!(section(&p1, Layer::MemorySnapshot).contains(&"a".repeat(80)));
    assert!(section(&p1, Layer::StableRules).contains("R:"));
    assert!(p1.manifest.data_items.iter().all(|d| !d.dropped));

    // Scenario k=3: budget stops after BOTH summaries — L2 proxy items
    // drop while the L1 blocks + scored recall ref survive (L2 → L1).
    let p3 = assemble(&LayeredInput {
        template: tpl_with_budgets(&template, t3, req3 - t3),
        inputs: inp.clone(),
        summaries: vec![
            summary("p2#0", 2, &"a".repeat(80), &["chron#1"]),
            summary("p2#1", 2, &"b".repeat(80), &["chron#2"]),
        ],
    })
    .expect("scenario 3");
    assert!(section(&p3, Layer::PerTurnState).is_empty());
    // Whole items only: L2 is exactly the surviving recall ref.
    assert_eq!(section(&p3, Layer::MemorySnapshot), "lore:r-low");
    assert!(section(&p3, Layer::StableRules).contains("R:"));
    assert!(section(&p3, Layer::StableRules).contains("L:"));
    let flags: Vec<bool> = p3.manifest.data_items.iter().map(|d| d.dropped).collect();
    assert_eq!(flags, vec![true, true, false], "s2, s1 drop; recall stays");

    // Scenario k=2: budget stops after s2 only — s1 (lower id) stays:
    // the proxy drops in reverse declared order (summary_id desc).
    let p2 = assemble(&LayeredInput {
        template: tpl_with_budgets(&template, t3, req2 - t3),
        inputs: inp,
        summaries: vec![
            summary("p2#0", 2, &"a".repeat(80), &["chron#1"]),
            summary("p2#1", 2, &"b".repeat(80), &["chron#2"]),
        ],
    })
    .expect("scenario 2");
    let l2 = section(&p2, Layer::MemorySnapshot);
    assert!(l2.contains(&"a".repeat(80)), "s1 survives");
    assert!(!l2.contains(&"b".repeat(80)), "s2 (higher id) drops first");
}

// --- pin 3: visibility (gs §1.6; A6 pass-through) -----------------------------------

#[test]
fn visibility_predicate_and_untagged_inputs_pass_through() {
    // Predicate contract: a record's tag is visible to an audience iff
    // at least as public (Gm < Player restriction order). The GM tag is
    // NOT visible to a Player audience; each audience sees its own tag
    // plus more-public ones.
    assert!(!Visibility::Gm.visible_to_audience(Visibility::Player));
    assert!(Visibility::Gm.visible_to_audience(Visibility::Gm));
    assert!(Visibility::Player.visible_to_audience(Visibility::Player));

    // Pass-through (A6): no input shape currently carries a tag
    // (SummaryRecord/QueuedTracker have no visibility field), so a
    // Player-audience assembly is IDENTICAL to a Gm-audience one —
    // filtering stays latent for future tagged inputs, and nothing is
    // silently dropped today.
    let full = |audience: Visibility| {
        let mut i = inputs();
        i.audience = audience;
        i.queued_tracker = Some(tracker());
        i.authoritative = vec![auth("pc-1", "auth-text")];
        i.recall_items = vec![recall(UnitKind::Lore, "lore-1", 0.5)];
        LayeredInput {
            template: tpl(
                "vis",
                &["rules", "pc_state"],
                vec![blk(
                    "core",
                    InjectionPosition::PreHistory,
                    "rules",
                    "A:{rules}",
                    512,
                )],
            ),
            inputs: i,
            summaries: vec![summary("p2#0", 2, "sum-text", &["chron#0"])],
        }
    };
    let p_player = assemble(&full(Visibility::Player)).expect("player assemble");
    let p_gm = assemble(&full(Visibility::Gm)).expect("gm assemble");
    assert_eq!(
        p_player, p_gm,
        "untagged inputs pass through for any audience"
    );
    // …and every item is present for both (no silent filtering).
    assert!(section(&p_player, Layer::StableRules).contains("rule-text"));
    assert!(section(&p_player, Layer::MemorySnapshot).contains("sum-text"));
    assert!(section(&p_player, Layer::MemorySnapshot).contains("lore:lore-1"));
    assert!(section(&p_player, Layer::PerTurnState).contains("auth-text"));
    assert!(section(&p_player, Layer::PerTurnState).contains("pass-1"));
}

// --- pin 6: tier snapshot + scope narrowing (obligation 2) ---------------------------

#[test]
fn tier_snapshot_reads_tier_2_3_only_and_scope_narrows() {
    let tmp = TempStore::new("tiers");
    let store = tmp.create();
    seed_summary(&store, "t1#0", 1, None, 3, &["chron#0"]); // tier 1: excluded
    seed_summary(&store, "t2#0", 2, None, 4, &["chron#1"]); // tier 2: in
    seed_summary(&store, "t3#0", 3, None, 5, &["chron#2"]); // tier 3: in
    seed_summary(&store, "t2#camp", 2, Some("camp"), 5, &["chron#3"]);

    // Scope None ⇒ every scope; tier 2 read before tier 3 (read order).
    let all = assemble_for_turn(&store, &inputs()).expect("assemble all scopes");
    let l2 = section(&all, Layer::MemorySnapshot);
    assert!(l2.contains("summary t2#0"), "tier 2 row in L2");
    assert!(l2.contains("summary t3#0"), "tier 3 row in L2");
    assert!(l2.contains("summary t2#camp"), "scope None = every scope");
    assert!(!l2.contains("summary t1#0"), "tier 1 excluded from L2");
    assert!(
        l2.find("summary t2#0") < l2.find("summary t3#0"),
        "tier 2 reads before tier 3"
    );

    // Scope Some narrows (obligation 2: scope is a pass-in parameter,
    // fed to get_summaries; pipeline/ untouched).
    let mut narrowed = inputs();
    narrowed.scope = Some("camp".to_string());
    let p = assemble_for_turn(&store, &narrowed).expect("assemble scoped");
    let l2b = section(&p, Layer::MemorySnapshot);
    assert!(
        l2b.contains("summary t2#camp"),
        "camp row survives narrowing"
    );
    assert!(
        !l2b.contains("summary t2#0"),
        "other-scope tier 2 drops out"
    );
    assert!(!l2b.contains("summary t3#0"), "tier 3 has no camp row");
}

// --- pin 7: manifest (A5/A7; gs:1321-1324) --------------------------------------------

#[test]
fn manifest_records_layers_filled_sources_and_overflow() {
    let template = tpl(
        "manifest",
        &["rules", "pc_state"],
        vec![
            blk(
                "core",
                InjectionPosition::PreHistory,
                "rules",
                "A:{rules}",
                10,
            ),
            blk(
                "final",
                InjectionPosition::PostHistoryFinalInstructions,
                "pc_state",
                "B:{pc_state}",
                4096,
            ),
        ],
    );
    let mut inp = inputs();
    inp.slot_values.insert("rules".to_string(), "x".repeat(400)); // overflows the budget-10 block
    inp.queued_tracker = Some(tracker());
    inp.authoritative = vec![auth("pc-1", "auth-text")];
    inp.recall_items = vec![recall(UnitKind::Lore, "lore-9", 0.9)];
    let prompt = assemble(&LayeredInput {
        template: template.clone(),
        inputs: inp,
        summaries: vec![summary("p2#0", 2, "sum", &["chron#7"])],
    })
    .expect("assemble");

    let m = &prompt.manifest;
    assert_eq!(m.config_name, "manifest");
    assert_eq!(m.content_hash, sha256_hex(b"manifest"));
    // template_items: layer FILLED via the slot→layer mapping (A5),
    // never the 0 placeholder; token_estimate = the FILLED-text
    // estimate ("exactly as sent").
    assert_eq!(m.template_items.len(), 2);
    assert!(m.template_items.iter().all(|t| t.layer != 0));
    assert_eq!(m.template_items[0].layer, Layer::StableRules.as_u8());
    assert_eq!(m.template_items[1].layer, Layer::PerTurnState.as_u8());
    let filled = estimate_tokens(&format!("A:{}", "x".repeat(400)));
    assert_eq!(m.template_items[0].token_estimate, filled);
    // A7: slot-fill overflow is RECORDED (estimate > budget), never
    // truncated — the full fill rides the section text.
    assert_eq!(m.template_items[0].budget_tokens, 10);
    assert!(filled > m.template_items[0].budget_tokens);
    assert!(section(&prompt, Layer::StableRules).contains(&"x".repeat(400)));
    // data_items: send order (summary, recall, tracker, authoritative),
    // source ids per item kind, dropped flags.
    let di = &m.data_items;
    assert_eq!(di.len(), 4);
    assert_eq!(di[0].layer, Layer::MemorySnapshot);
    assert_eq!(di[0].source_ids, vec!["chron#7".to_string()]);
    assert_eq!(di[0].token_estimate, estimate_tokens("sum"));
    assert_eq!(di[1].source_ids, vec!["prov-lore-9".to_string()]); // recall provenance
    assert_eq!(di[2].layer, Layer::PerTurnState);
    assert_eq!(di[2].source_ids, vec!["pass-1".to_string()]); // tracker pass_id
    assert_eq!(di[3].source_ids, vec!["pc-1".to_string()]); // authoritative id
    assert!(di.iter().all(|d| !d.dropped));
}

// --- pin 8: determinism (same inputs ⇒ identical output) ------------------------------

#[test]
fn determinism_same_inputs_identical_output() {
    // Pure core: two runs over equal inputs are byte-identical.
    let build = || {
        let mut i = inputs();
        i.queued_tracker = Some(tracker());
        i.authoritative = vec![auth("pc-1", "auth-text")];
        i.recall_items = vec![recall(UnitKind::Lore, "lore-1", 0.5)];
        LayeredInput {
            template: tpl(
                "det",
                &["rules", "pc_state"],
                vec![blk(
                    "core",
                    InjectionPosition::PreHistory,
                    "rules",
                    "A:{rules}",
                    512,
                )],
            ),
            inputs: i,
            summaries: vec![summary("p2#0", 2, "sum-text", &["chron#0"])],
        }
    };
    let a = assemble(&build()).expect("run 1");
    let b = assemble(&build()).expect("run 2");
    assert_eq!(a, b, "pure core is deterministic");

    // I/O seam: same store + inputs twice ⇒ identical.
    let tmp = TempStore::new("determinism");
    let store = tmp.create();
    seed_summary(&store, "t2#0", 2, None, 4, &["chron#1"]);
    let inp = inputs();
    let a = assemble_for_turn(&store, &inp).expect("run 1");
    let b = assemble_for_turn(&store, &inp).expect("run 2");
    assert_eq!(a, b, "I/O seam is deterministic");
}

// --- A2: budget derivation is config-sourced -------------------------------------------

#[test]
fn budget_derivation_is_config_sourced() {
    let template = tpl(
        "budgets",
        &["rules", "pc_state", "lore"],
        vec![
            blk("a", InjectionPosition::PreHistory, "rules", "x", 100),
            blk("b", InjectionPosition::PreHistory, "lore", "x", 50),
            blk(
                "c",
                InjectionPosition::PostHistoryFinalInstructions,
                "pc_state",
                "x",
                25,
            ),
        ],
    );
    // Per-layer budget = Σ block budgets mapped to that layer (A2);
    // every layer present, zero when no block maps to it.
    let lb = layer_budgets(&template);
    assert_eq!(lb.len(), 3);
    assert_eq!(lb[&Layer::StableRules], 150);
    assert_eq!(lb[&Layer::MemorySnapshot], 0);
    assert_eq!(lb[&Layer::PerTurnState], 25);
    // The fit target is the derived TOTAL (Σ every block budget).
    assert_eq!(total_budget(&template), 175);
    // Slot→layer mapping (D-2) over the closed slot vocabulary.
    assert_eq!(slot_layer("rules"), Layer::StableRules);
    assert_eq!(slot_layer("lore"), Layer::StableRules);
    assert_eq!(slot_layer("pc_state"), Layer::PerTurnState);
    assert_eq!(slot_layer("scene_tracker"), Layer::PerTurnState);
    assert_eq!(slot_layer("calendar_date"), Layer::PerTurnState);
    assert_eq!(slot_layer("anything_else"), Layer::MemorySnapshot);
}

// --- obligation 3: T5's compression hook accepts T6's real check ----------------------

#[test]
fn compression_hook_is_swappable_and_changes_behavior() {
    // T5's exact fn-pointer type — a plain fn item coerces (no captures).
    let hook: CompressionCheck = compression_check_tiers;
    let tmp = TempStore::new("hook");
    let store = tmp.create();
    seed_summary(&store, "t#0", 1, Some("keep"), 9, &["chron#0"]);
    let mut ctx = RecallContext::new(&store, "p1", 9);
    ctx.current_scope = Some("hall".to_string());
    // Trigger state present (uncaptured tier-1 material + scene
    // boundary): the swapped-in hook raises a 1→2 request…
    assert!(matches!(hook(&ctx), Ok(Some(_))));
    // …while T5's noop still parks None (unchanged).
    assert!(matches!(compression_check_noop(&ctx), Ok(None)));
    // The context field accepts the fn item by assignment — that is the
    // whole obligation: the caller wires `ctx.compression_check =
    // compression_check_tiers` before the recall pass; no compaction/
    // edits needed.
    ctx.compression_check = compression_check_tiers;
    assert!(matches!((ctx.compression_check)(&ctx), Ok(Some(_))));
}

// --- §9 stage adapter (gs:1325): the pass runs via flow::run ---------------------------

#[test]
fn assemble_pass_runs_as_stage_with_no_effects() {
    let tmp = TempStore::new("stage");
    let store = tmp.create();
    seed_summary(&store, "t2#0", 2, None, 4, &["chron#1"]);
    let mut executor = DoltStoreExecutor::new(&store);
    let ctx = AssemblyContext {
        store: &store,
        inputs: inputs(),
        assembled: None,
    };
    let outcome = flow::run(&assemble_pass(), "pass-a", ctx, &mut executor);
    match outcome {
        Outcome::Success {
            pass_id,
            context,
            model_calls,
        } => {
            assert_eq!(pass_id, "pass-a");
            // A4: no new Effect variant — the prompt rides the context
            // and no model call is made.
            assert!(model_calls.is_empty());
            let prompt = context.assembled.expect("stage fills assembled");
            assert!(section(&prompt, Layer::MemorySnapshot).contains("summary t2#0"));
        }
        _ => panic!("expected Success"),
    }
}

#[test]
fn assemble_stage_failure_names_the_step() {
    let tmp = TempStore::new("stage-fail");
    let store = tmp.create();
    let mut bad = inputs();
    bad.slot_values.clear(); // declared slots unfilled ⇒ named failure
    let mut executor = DoltStoreExecutor::new(&store);
    let ctx = AssemblyContext {
        store: &store,
        inputs: bad,
        assembled: None,
    };
    let outcome = flow::run(&assemble_pass(), "pass-b", ctx, &mut executor);
    match outcome {
        Outcome::Failed(f) => {
            assert_eq!(f.step, ASSEMBLE_STAGE);
            assert!(matches!(
                f.error,
                FlowError::StageFailed { step, .. } if step == ASSEMBLE_STAGE
            ));
        }
        _ => panic!("expected Failed"),
    }
}
