//! 0009-T2 integration suite: prompt-config records (§6.2) — default
//! materialization at creation, the override/fallback floor (default is
//! the floor on ANY missing/corrupt/invalid row), tuning guardrails
//! (budget ceiling / slot whitelist / profile-exists), and the
//! inspection-manifest shape. T7 fills `layer` values; T8 owns runtime
//! profile resolution — this suite pins T2's storage + guardrails only.
//!
//! 0010-T4 extension: simulation budget config (§7.5) — default-budget
//! resolution, legacy-row wholesale fallback, named ceiling guards, and
//! strict budget-field round-trip.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::llm::{LlmConfig, Profile, Role, WireFormat};
use serious_tavern::prompt_config::{
    Block, DEFAULT_ACTIVE_THREAD_TOKEN_BUDGET, DEFAULT_BACKGROUND_TOKEN_BUDGET,
    DEFAULT_PLAYER_ADJACENT_TOKEN_BUDGET, DEFAULT_TICK_TOKEN_BUDGET, InjectionPosition,
    MAX_BLOCK_TOKEN_BUDGET, MAX_TICK_TOKEN_BUDGET, MAX_TIER_TOKEN_BUDGET, PromptConfigError,
    PromptTemplate, SLOT_VOCABULARY, SimulationBudget, estimate_tokens, itemize,
    materialize_defaults, resolve, set_override,
};
use serious_tavern::store::Store;

// --- fixtures ------------------------------------------------------------------

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule;
/// arcs.rs TempStore verbatim).
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-pc-{}-{}-{}.doltlite",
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

/// Minimal VALID template (one block, one declared slot) for override
/// tests — `content_hash` is inspection identity, callers set freely.
fn tpl(config: &str, role: Role) -> PromptTemplate {
    PromptTemplate {
        config_name: config.to_string(),
        role,
        slots: vec!["rules".to_string()],
        blocks: vec![Block {
            id: "b0".to_string(),
            position: InjectionPosition::PreHistory,
            slot: "rules".to_string(),
            text: "obey {rules}".to_string(),
            budget_tokens: 100,
        }],
        profile: None,
        simulation_budget: SimulationBudget::default(),
        content_hash: "test-hash".to_string(),
    }
}

/// Stub `LlmConfig` carrying one profile named `present` (the
/// profile-exists guardrail check runs only when a config is supplied).
fn stub_llm() -> LlmConfig {
    LlmConfig {
        profiles: BTreeMap::from([(
            "present".to_string(),
            Profile {
                base_url: "http://localhost:1234/v1".to_string(),
                model: "test-model".to_string(),
                format: WireFormat::Chat,
                api_key_env: None,
                source: None,
                fallback: Vec::new(),
                params: None,
            },
        )]),
        roles: BTreeMap::new(),
    }
}

/// Row count under one config name (SQL escape hatch).
fn row_count(store: &Store, config: &str) -> usize {
    store
        .query(
            "SELECT role FROM prompt_configs WHERE config_name = ?",
            &[doltlite::Value::Text(config.to_string())],
        )
        .map(|rows| rows.len())
        .expect("count rows")
}

// --- tests ------------------------------------------------------------------------

/// T2 D-4: materialization writes exactly one default row per
/// [`Role::ALL`] under the config name, and resolve returns them. Also
/// pins the role-key invariant: stored role strings are exactly the
/// snake_case keys the parse path accepts (materialize → resolve
/// round-trip would break otherwise).
#[test]
fn materialize_writes_one_row_per_role_and_resolve_returns_defaults() {
    let tmp = TempStore::new("materialize");
    let store = tmp.create();
    materialize_defaults(&store, "default").expect("materialize defaults");
    assert_eq!(row_count(&store, "default"), Role::ALL.len());
    let mut seen: Vec<String> = Vec::new();
    for role in Role::ALL {
        let tpl = resolve(&store, "default", role).expect("resolve default");
        assert_eq!(tpl.role, role);
        assert_eq!(tpl.config_name, "default");
        assert!(!tpl.blocks.is_empty(), "default blocks exist");
        for slot in &tpl.slots {
            assert!(
                SLOT_VOCABULARY.contains(&slot.as_str()),
                "slot {slot} in vocabulary"
            );
        }
        for block in &tpl.blocks {
            assert!(tpl.slots.contains(&block.slot), "block slot declared");
            assert!(block.budget_tokens <= MAX_BLOCK_TOKEN_BUDGET);
        }
        seen.push(tpl.content_hash);
    }
    // Deterministic identity: re-resolve yields the same hashes.
    for (role, hash) in Role::ALL.iter().zip(&seen) {
        assert_eq!(
            resolve(&store, "default", *role)
                .expect("resolve")
                .content_hash,
            *hash
        );
    }
}

/// T2 D-3: a valid override wins over the default, per role (isolation),
/// and edits REPLACE in place — UPSERT keeps the row count flat (no
/// history table; single-version model).
#[test]
fn override_wins_and_edits_replace_in_place() {
    let tmp = TempStore::new("override");
    let store = tmp.create();
    materialize_defaults(&store, "default").expect("materialize");
    let mut edited = tpl("default", Role::Narration);
    edited.blocks[0].text = "custom narration rules".to_string();
    edited.blocks[0].budget_tokens = 777;
    edited.content_hash = "edited-hash".to_string();
    set_override(&store, "default", &edited, None).expect("set override");
    let resolved = resolve(&store, "default", Role::Narration).expect("resolve");
    assert_eq!(resolved.content_hash, "edited-hash");
    assert_eq!(resolved.blocks[0].text, "custom narration rules");
    // Per-role isolation: other roles still resolve their defaults.
    let other = resolve(&store, "default", Role::Embedding).expect("resolve");
    assert_ne!(other.content_hash, "edited-hash");
    // Edit again in place: latest state wins, row count stays flat.
    edited.blocks[0].budget_tokens = 888;
    edited.content_hash = "edited-hash-2".to_string();
    set_override(&store, "default", &edited, None).expect("re-edit");
    assert_eq!(
        resolve(&store, "default", Role::Narration)
            .expect("resolve")
            .content_hash,
        "edited-hash-2"
    );
    assert_eq!(row_count(&store, "default"), Role::ALL.len());
}

/// T2 D-3 floor behavior: resolve NEVER errors on a missing/corrupt/
/// invalid row — the default is the floor. Corrupt JSON, a guardrail-
/// invalid payload, and an absent config name all fall back; the
/// corrupt-row damage stays isolated to its own role.
#[test]
fn corrupt_or_invalid_rows_fall_back_to_default() {
    let tmp = TempStore::new("fallback");
    let store = tmp.create();
    materialize_defaults(&store, "default").expect("materialize");
    let pristine = resolve(&store, "default", Role::Narration).expect("resolve");
    let sim_pristine = resolve(&store, "default", Role::Simulation).expect("resolve");
    // 1. Corrupt JSON in the template cell.
    store
        .query(
            "UPDATE prompt_configs SET template = '{corrupt' WHERE config_name = ? AND role = ?",
            &[
                doltlite::Value::Text("default".to_string()),
                doltlite::Value::Text(Role::Narration.key()),
            ],
        )
        .expect("corrupt row");
    let corrupted = resolve(&store, "default", Role::Narration).expect("resolve corrupt");
    assert_eq!(corrupted, pristine, "corrupt row falls back to default");
    // Isolation: other roles untouched by the damage.
    assert_eq!(
        resolve(&store, "default", Role::Simulation).expect("resolve"),
        sim_pristine
    );
    // 2. Valid JSON but guardrail-invalid (budget over ceiling).
    let mut over = tpl("default", Role::Narration);
    over.blocks[0].budget_tokens = MAX_BLOCK_TOKEN_BUDGET + 1;
    store
        .query(
            "UPDATE prompt_configs SET template = ? WHERE config_name = ? AND role = ?",
            &[
                doltlite::Value::Text(serde_json::to_string(&over).expect("json")),
                doltlite::Value::Text("default".to_string()),
                doltlite::Value::Text(Role::Narration.key()),
            ],
        )
        .expect("plant invalid row");
    assert_eq!(
        resolve(&store, "default", Role::Narration).expect("resolve invalid"),
        pristine,
        "guardrail-invalid row falls back to default"
    );
    // 3. Absent config name: no rows at all → default, never an error.
    let absent = resolve(&store, "no_such_config", Role::Narration).expect("resolve absent");
    assert_eq!(absent.config_name, "no_such_config");
    assert!(!absent.blocks.is_empty());
}

/// Review F1 pin: a typed-wrong cell (BLOB / INTEGER where TEXT belongs)
/// is ROW-level corruption — named `Invalid`, never a hard read error —
/// and resolve floors it to the default like any other row-level
/// failure. Per-role isolation intact (direct-SQL precedent: the
/// fallback-floor test above).
#[test]
fn typed_wrong_row_cell_floors_to_default() {
    let tmp = TempStore::new("typed-wrong");
    let store = tmp.create();
    materialize_defaults(&store, "default").expect("materialize");
    let narr_pristine = resolve(&store, "default", Role::Narration).expect("resolve");
    let emb_pristine = resolve(&store, "default", Role::Embedding).expect("resolve");
    let sim_pristine = resolve(&store, "default", Role::Simulation).expect("resolve");
    // BLOB cell where TEXT belongs.
    store
        .query(
            "UPDATE prompt_configs SET template = x'00ff' WHERE config_name = ? AND role = ?",
            &[
                doltlite::Value::Text("default".to_string()),
                doltlite::Value::Text(Role::Narration.key()),
            ],
        )
        .expect("plant blob cell");
    assert_eq!(
        resolve(&store, "default", Role::Narration).expect("resolve blob row"),
        narr_pristine,
        "typed-wrong cell floors to default, no hard error"
    );
    // INTEGER cell on another role: same floor.
    store
        .query(
            "UPDATE prompt_configs SET template = 42 WHERE config_name = ? AND role = ?",
            &[
                doltlite::Value::Text("default".to_string()),
                doltlite::Value::Text(Role::Embedding.key()),
            ],
        )
        .expect("plant integer cell");
    assert_eq!(
        resolve(&store, "default", Role::Embedding).expect("resolve integer row"),
        emb_pristine,
        "typed-wrong cell floors to default, no hard error"
    );
    // Isolation: the untouched role still serves its row.
    assert_eq!(
        resolve(&store, "default", Role::Simulation).expect("resolve"),
        sim_pristine
    );
}

/// T2 D-5 guardrails, named errors: budget ceiling, slot whitelist
/// (both directions), profile-exists (only when an LlmConfig is
/// supplied), and the config_name key agreement.
#[test]
fn guardrail_named_errors() {
    let tmp = TempStore::new("guardrails");
    let store = tmp.create();
    materialize_defaults(&store, "default").expect("materialize");
    // 1. Budget ceiling: 8_193 > 8_192 refused by name.
    let mut over = tpl("default", Role::Narration);
    over.blocks[0].budget_tokens = MAX_BLOCK_TOKEN_BUDGET + 1;
    match set_override(&store, "default", &over, None) {
        Err(PromptConfigError::BudgetOverCeiling {
            block,
            budget,
            ceiling,
        }) => {
            assert_eq!(block, "b0");
            assert_eq!(budget, MAX_BLOCK_TOKEN_BUDGET + 1);
            assert_eq!(ceiling, MAX_BLOCK_TOKEN_BUDGET);
        }
        other => panic!("expected BudgetOverCeiling, got {other:?}"),
    }
    // Boundary: exactly at the ceiling is allowed.
    let mut at = tpl("default", Role::Narration);
    at.blocks[0].budget_tokens = MAX_BLOCK_TOKEN_BUDGET;
    set_override(&store, "default", &at, None).expect("ceiling boundary allowed");
    // 2. Slot whitelist: block slot the template never declares.
    let mut undeclared = tpl("default", Role::Narration);
    undeclared.blocks[0].slot = "lore".to_string();
    match set_override(&store, "default", &undeclared, None) {
        Err(PromptConfigError::UnknownSlot { slot }) => assert_eq!(slot, "lore"),
        other => panic!("expected UnknownSlot, got {other:?}"),
    }
    // Declared slot outside the closed vocabulary.
    let mut out_of_vocab = tpl("default", Role::Narration);
    out_of_vocab.slots = vec!["bogus_slot".to_string()];
    match set_override(&store, "default", &out_of_vocab, None) {
        Err(PromptConfigError::UnknownSlot { slot }) => assert_eq!(slot, "bogus_slot"),
        other => panic!("expected UnknownSlot, got {other:?}"),
    }
    // 3. Profile-exists: no check without a config; named refusal with.
    let mut bound = tpl("default", Role::Narration);
    bound.profile = Some("missing".to_string());
    set_override(&store, "default", &bound, None).expect("no config = no check");
    let llm = stub_llm();
    match set_override(&store, "default", &bound, Some(&llm)) {
        Err(PromptConfigError::ProfileNotFound { profile }) => assert_eq!(profile, "missing"),
        other => panic!("expected ProfileNotFound, got {other:?}"),
    }
    bound.profile = Some("present".to_string());
    set_override(&store, "default", &bound, Some(&llm)).expect("existing profile allowed");
    // 4. Key agreement: the template's config_name must match the key.
    let mismatched = tpl("other", Role::Narration);
    match set_override(&store, "default", &mismatched, None) {
        Err(PromptConfigError::Invalid(m)) => assert!(m.contains("other"), "{m}"),
        other => panic!("expected Invalid, got {other:?}"),
    }
    // UnknownRole is the named parse-path variant (role keys are
    // type-guaranteed on every write path; the variant names the
    // offending text for corrupt/direct-SQL reads).
    let err = PromptConfigError::UnknownRole {
        role: "bogus".to_string(),
    };
    assert!(err.to_string().contains("bogus"));
}

/// T2 D-6: the inspection manifest pins the shape T7 consumes — block
/// ids `{config}:{role}:{n}` in block order, `layer` pinned at 0 until
/// T7 fills values, deterministic token estimates, pass-through fields.
#[test]
fn itemize_golden_shape() {
    let mut source = tpl("golden", Role::SceneTracker);
    source.content_hash = "golden-hash".to_string();
    source.blocks = vec![
        Block {
            id: "first".to_string(),
            position: InjectionPosition::PreHistory,
            slot: "rules".to_string(),
            text: "aaaa".to_string(), // 4 chars → 1 token
            budget_tokens: 10,
        },
        Block {
            id: "second".to_string(),
            position: InjectionPosition::PostHistoryFinalInstructions,
            slot: "rules".to_string(),
            text: "aaaaa".to_string(), // 5 chars → 2 tokens (ceil)
            budget_tokens: 20,
        },
    ];
    let manifest = itemize(&source);
    assert_eq!(manifest.config_name, "golden");
    assert_eq!(manifest.content_hash, "golden-hash");
    assert_eq!(manifest.items.len(), 2);
    assert_eq!(manifest.items[0].block_id, "golden:scene_tracker:0");
    assert_eq!(manifest.items[1].block_id, "golden:scene_tracker:1");
    for item in &manifest.items {
        assert_eq!(item.role, Role::SceneTracker);
        assert_eq!(item.layer, 0, "layer pinned until T7");
    }
    assert_eq!(manifest.items[0].position, InjectionPosition::PreHistory);
    assert_eq!(
        manifest.items[1].position,
        InjectionPosition::PostHistoryFinalInstructions
    );
    assert_eq!(manifest.items[0].token_estimate, 1);
    assert_eq!(manifest.items[1].token_estimate, 2);
    assert_eq!(manifest.items[0].budget_tokens, 10);
    assert_eq!(manifest.items[1].budget_tokens, 20);
}

/// The deterministic estimator: ceil(chars / 4), golden + monotonic, no
/// tables/network/clock (pure fn, stable across runs).
#[test]
fn estimator_golden_and_monotonic() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("a"), 1);
    assert_eq!(estimate_tokens("abcd"), 1, "4 chars = 1 token");
    assert_eq!(estimate_tokens("abcde"), 2, "5 chars = 2 tokens (ceil)");
    assert_eq!(
        estimate_tokens("aaaa"),
        estimate_tokens("bbbb"),
        "content-independent"
    );
    // Monotonic non-decreasing over growing inputs.
    let mut previous = 0;
    for len in 0..64usize {
        let estimate = estimate_tokens(&"x".repeat(len));
        assert!(estimate >= previous, "monotonic at len {len}");
        assert_eq!(
            estimate,
            len.div_ceil(4) as u32,
            "ceil formula at len {len}"
        );
        previous = estimate;
    }
}

// --- 0010-T4: simulation budget config (§7.5) --------------------------------

/// T4 §7: the materialized default config resolves the budget fields —
/// uniform [`SimulationBudget::default()`] on EVERY role (single record
/// shape; Simulation is the meaningful consumer), pinned to the named
/// DEFAULT_* consts; re-resolve is stable.
#[test]
fn default_config_resolves_budget_fields() {
    let tmp = TempStore::new("budget-default");
    let store = tmp.create();
    materialize_defaults(&store, "default").expect("materialize defaults");
    let expected = SimulationBudget::default();
    for role in Role::ALL {
        let tpl = resolve(&store, "default", role).expect("resolve default");
        assert_eq!(
            tpl.simulation_budget, expected,
            "uniform default budget on {role:?}"
        );
    }
    // The manual Default impl IS the named consts (single source).
    assert_eq!(expected.budget_tokens, DEFAULT_TICK_TOKEN_BUDGET);
    assert_eq!(
        expected.player_adjacent_tokens,
        DEFAULT_PLAYER_ADJACENT_TOKEN_BUDGET
    );
    assert_eq!(
        expected.active_thread_tokens,
        DEFAULT_ACTIVE_THREAD_TOKEN_BUDGET
    );
    assert_eq!(expected.background_tokens, DEFAULT_BACKGROUND_TOKEN_BUDGET);
    // Re-resolve stable (Simulation is the meaningful role).
    let first = resolve(&store, "default", Role::Simulation).expect("resolve");
    let again = resolve(&store, "default", Role::Simulation).expect("re-resolve");
    assert_eq!(first, again, "re-resolve stable");
}

/// T4 §4: a legacy row (0009-era JSON without the `simulation_budget`
/// key) fails strict deserialization → the row-level floor → WHOLESALE
/// fallback to the default — same behavior as corrupt rows, no migration.
#[test]
fn legacy_row_without_budget_field_falls_back_to_default() {
    let tmp = TempStore::new("budget-legacy");
    let store = tmp.create();
    materialize_defaults(&store, "default").expect("materialize defaults");
    let pristine = resolve(&store, "default", Role::Simulation).expect("resolve");
    let narr_pristine = resolve(&store, "default", Role::Narration).expect("resolve");
    // Strip the budget key from the stored JSON: emulate the pre-T4 row.
    let mut value = serde_json::to_value(&pristine).expect("template to json");
    // Mechanism pinning (review nit #1): plant CUSTOM block content
    // alongside the stripped key — whole-row fallback must discard the
    // override content wholesale. A field-granular #[serde(default)]
    // implementation would instead keep the custom content and default
    // only the budget, which the assertion below would catch.
    let Some(serde_json::Value::String(text)) = value.pointer_mut("/blocks/0/text") else {
        panic!("first block text not a string");
    };
    text.push_str(" [legacy-custom]");
    value
        .as_object_mut()
        .expect("template object")
        .remove("simulation_budget");
    store
        .query(
            "UPDATE prompt_configs SET template = ? WHERE config_name = ? AND role = ?",
            &[
                doltlite::Value::Text(serde_json::to_string(&value).expect("legacy json")),
                doltlite::Value::Text("default".to_string()),
                doltlite::Value::Text(Role::Simulation.key()),
            ],
        )
        .expect("plant legacy row");
    assert_eq!(
        resolve(&store, "default", Role::Simulation).expect("resolve legacy"),
        pristine,
        "legacy row falls back wholesale to the default"
    );
    // Isolation: other roles untouched by the planted row.
    assert_eq!(
        resolve(&store, "default", Role::Narration).expect("resolve"),
        narr_pristine
    );
}

/// Assert `set_override` refuses `template` with the named budget-ceiling
/// error (T4 guardrails: the error names the offending field).
fn expect_budget_ceiling_error(
    store: &Store,
    template: &PromptTemplate,
    field: &str,
    value: u32,
    ceiling: u32,
) {
    match set_override(store, "default", template, None) {
        Err(PromptConfigError::SimulationBudgetOverCeiling {
            field: got_field,
            value: got_value,
            ceiling: got_ceiling,
        }) => {
            assert_eq!(got_field, field);
            assert_eq!(got_value, value);
            assert_eq!(got_ceiling, ceiling);
        }
        other => panic!("expected SimulationBudgetOverCeiling, got {other:?}"),
    }
}

/// T4 §3/§7: the ceiling guards name the offending field — tick total
/// over [`MAX_TICK_TOKEN_BUDGET`], each tier over [`MAX_TIER_TOKEN_BUDGET`]
/// — and the resolve floor catches planted over-budget rows.
#[test]
fn budget_ceiling_guard_named_errors() {
    let tmp = TempStore::new("budget-guard");
    let store = tmp.create();
    materialize_defaults(&store, "default").expect("materialize defaults");
    let pristine = resolve(&store, "default", Role::Narration).expect("resolve");
    // 1. Tick total over the ceiling: named error, ceiling named.
    let mut over = tpl("default", Role::Narration);
    over.simulation_budget.budget_tokens = MAX_TICK_TOKEN_BUDGET + 1;
    expect_budget_ceiling_error(
        &store,
        &over,
        "budget_tokens",
        MAX_TICK_TOKEN_BUDGET + 1,
        MAX_TICK_TOKEN_BUDGET,
    );
    // Boundary: exactly at the ceiling is allowed.
    let mut at = tpl("default", Role::Narration);
    at.simulation_budget.budget_tokens = MAX_TICK_TOKEN_BUDGET;
    set_override(&store, "default", &at, None).expect("tick ceiling boundary allowed");
    // 2. Each tier over MAX_TIER_TOKEN_BUDGET: named per field.
    let mut over_tier = tpl("default", Role::Narration);
    over_tier.simulation_budget.player_adjacent_tokens = MAX_TIER_TOKEN_BUDGET + 1;
    expect_budget_ceiling_error(
        &store,
        &over_tier,
        "player_adjacent_tokens",
        MAX_TIER_TOKEN_BUDGET + 1,
        MAX_TIER_TOKEN_BUDGET,
    );
    let mut over_tier = tpl("default", Role::Narration);
    over_tier.simulation_budget.active_thread_tokens = MAX_TIER_TOKEN_BUDGET + 1;
    expect_budget_ceiling_error(
        &store,
        &over_tier,
        "active_thread_tokens",
        MAX_TIER_TOKEN_BUDGET + 1,
        MAX_TIER_TOKEN_BUDGET,
    );
    let mut over_tier = tpl("default", Role::Narration);
    over_tier.simulation_budget.background_tokens = MAX_TIER_TOKEN_BUDGET + 1;
    expect_budget_ceiling_error(
        &store,
        &over_tier,
        "background_tokens",
        MAX_TIER_TOKEN_BUDGET + 1,
        MAX_TIER_TOKEN_BUDGET,
    );
    // Guard precedence (review nit #2): with BOTH the tick total and a
    // tier field over the ceiling, the tick-total guard fires first —
    // pin the named-error precedence so a future guard reorder is caught.
    let mut both = tpl("default", Role::Narration);
    both.simulation_budget.budget_tokens = MAX_TICK_TOKEN_BUDGET + 1;
    both.simulation_budget.background_tokens = MAX_TIER_TOKEN_BUDGET + 1;
    expect_budget_ceiling_error(
        &store,
        &both,
        "budget_tokens",
        MAX_TICK_TOKEN_BUDGET + 1,
        MAX_TICK_TOKEN_BUDGET,
    );
    // Display text pin (§3).
    let err = PromptConfigError::SimulationBudgetOverCeiling {
        field: "budget_tokens".to_string(),
        value: 1,
        ceiling: 2,
    };
    assert_eq!(
        err.to_string(),
        "simulation budget budget_tokens 1 exceeds ceiling 2"
    );
    // 3. Floor: a planted over-budget row (direct SQL, bypassing the
    //    write guard) falls back to the default on resolve.
    let mut planted = tpl("default", Role::Narration);
    planted.simulation_budget.budget_tokens = MAX_TICK_TOKEN_BUDGET + 1;
    planted.content_hash = "over-budget".to_string();
    store
        .query(
            "UPDATE prompt_configs SET template = ? WHERE config_name = ? AND role = ?",
            &[
                doltlite::Value::Text(serde_json::to_string(&planted).expect("json")),
                doltlite::Value::Text("default".to_string()),
                doltlite::Value::Text(Role::Narration.key()),
            ],
        )
        .expect("plant over-budget row");
    assert_eq!(
        resolve(&store, "default", Role::Narration).expect("resolve over-budget"),
        pristine,
        "over-budget row falls back to the default"
    );
}

/// T4 §2/§7: the budget field round-trips strictly (serde; nested
/// `deny_unknown_fields`), and an unknown key INSIDE `simulation_budget`
/// rejects the row → the resolve floor falls back to the default.
#[test]
fn budget_field_strict_round_trip() {
    // 1. Round-trip: a template carrying a budget survives
    //    serialize → deserialize unchanged.
    let mut original = tpl("default", Role::Simulation);
    original.simulation_budget.budget_tokens = 1_234;
    original.simulation_budget.player_adjacent_tokens = 500;
    original.simulation_budget.active_thread_tokens = 400;
    original.simulation_budget.background_tokens = 334;
    let json = serde_json::to_string(&original).expect("serialize");
    let back: PromptTemplate = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back, original, "budget field round-trips");
    assert_eq!(back.simulation_budget.budget_tokens, 1_234);
    // 2. Unknown key inside simulation_budget → nested deny_unknown_fields
    //    rejects the row → resolve floors to the default.
    let tmp = TempStore::new("budget-strict");
    let store = tmp.create();
    materialize_defaults(&store, "default").expect("materialize defaults");
    let pristine = resolve(&store, "default", Role::Simulation).expect("resolve");
    let mut value = serde_json::to_value(&original).expect("template to json");
    value
        .as_object_mut()
        .expect("template object")
        .get_mut("simulation_budget")
        .expect("budget object")
        .as_object_mut()
        .expect("budget object")
        .insert("extra_key".to_string(), serde_json::Value::Bool(true));
    store
        .query(
            "UPDATE prompt_configs SET template = ? WHERE config_name = ? AND role = ?",
            &[
                doltlite::Value::Text(serde_json::to_string(&value).expect("json")),
                doltlite::Value::Text("default".to_string()),
                doltlite::Value::Text(Role::Simulation.key()),
            ],
        )
        .expect("plant unknown-key row");
    assert_eq!(
        resolve(&store, "default", Role::Simulation).expect("resolve unknown-key row"),
        pristine,
        "nested deny_unknown_fields floors to the default"
    );
}
