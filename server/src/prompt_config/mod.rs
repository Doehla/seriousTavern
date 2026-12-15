//! Prompt-config records (§6.2, task 0009-T2): named template sets keyed
//! by the `prompt_config` selection word segment, one row per role.
//!
//! Model (user ruling 2026-12-13, amending spec "versioned"): built-in
//! defaults are code constants ([`defaults`]) — single version, no edit
//! history; a user override is a current-state store record
//! ([`dal::set_override`], edits overwrite in place, nothing retained);
//! [`resolve`] falls back to the default on ANY missing/corrupt/invalid
//! row — the default is the floor, never a hard read error. T2 pins
//! shapes and storage only: T7 reads budgets/positions for assembly, T8
//! owns runtime profile resolution.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::llm::config::{LlmConfig, Role};
use crate::store::StoreError;

pub(crate) mod dal;
pub(crate) mod defaults;

pub use dal::{ensure_tables, get_override, set_override};

// --- constants (guardrails + estimator; D-5) -----------------------------------

/// Hard ceiling on a single block's `budget_tokens` (tuning guardrail
/// §6.2 "tune within guardrails"; named const pinned in code per T2 D-5).
pub const MAX_BLOCK_TOKEN_BUDGET: u32 = 8_192;

/// Ceiling on the per-tick simulation total LLM token budget
/// ([`SimulationBudget::budget_tokens`]; §7.5). 4× the block ceiling: a
/// tick composes multiple blocks and multiple calls per window, so the
/// total must exceed the per-block ceiling with headroom; bounds cost
/// order-of-magnitude (§6.2 "tune within guardrails"; D-5 precedent).
pub const MAX_TICK_TOKEN_BUDGET: u32 = 32_768;

/// Ceiling on EACH LOD tier allocation in [`SimulationBudget`] (§7.5):
/// half the tick ceiling — no single tier can monopolize the tick budget;
/// preserves salience-order distribution headroom (§7.5:1666-1668).
pub const MAX_TIER_TOKEN_BUDGET: u32 = 16_384;

/// Default per-tick simulation LLM token budget (§7.5): a tick starts at
/// single-block scale.
pub const DEFAULT_TICK_TOKEN_BUDGET: u32 = 8_192;

/// Default "player-adjacent" LOD tier token allocation (§7.5): the
/// highest-salience tier gets the largest share.
pub const DEFAULT_PLAYER_ADJACENT_TOKEN_BUDGET: u32 = 4_096;

/// Default "active-thread entities" LOD tier token allocation (§7.5).
pub const DEFAULT_ACTIVE_THREAD_TOKEN_BUDGET: u32 = 2_048;

/// Default "background world" LOD tier token allocation (§7.5):
/// batched-org calls only.
pub const DEFAULT_BACKGROUND_TOKEN_BUDGET: u32 = 2_048;

/// Chars-per-token divisor for the deterministic estimator — the single
/// swap point for a future tokenizer (no new deps; no tables/network/
/// clock). Integer-typed (no f64 truncation risk); ceiling division via
/// `div_ceil`.
pub const CHARS_PER_TOKEN: usize = 4;

/// Closed slot vocabulary (§6.2 named placeholders: PC state, scene
/// tracker, rules, calendar date, lore). Every template slot — declared
/// or block-bound — must be a member (T2 D-5 whitelist).
pub const SLOT_VOCABULARY: [&str; 5] = [
    "pc_state",
    "scene_tracker",
    "rules",
    "calendar_date",
    "lore",
];

// --- record shapes (D-1) ---------------------------------------------------------

/// Where a block is injected into the assembled prompt (§6.2). Minimal
/// 2-value set (T2 ruling A2): post-history final instructions named by
/// the spec; pre-history covers everything before the conversation
/// history. Additive later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum InjectionPosition {
    /// Injected before the conversation history (system/context side).
    PreHistory,
    /// Injected after the history as the final instructions (§6.2
    /// post-history final-instructions).
    PostHistoryFinalInstructions,
}

/// One ordered content block (§6.2 "ordered content blocks"; array order
/// IS order). `budget_tokens` is config, never hardcoded (0009:17; T7
/// reads it for budget-fit drops).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Block {
    /// Stable block name (user-visible; unique within a template).
    pub id: String,
    /// Injection position (closed enum).
    pub position: InjectionPosition,
    /// Slot this block fills — must be declared in the template `slots`.
    pub slot: String,
    /// Template text with `{slot}` placeholders.
    pub text: String,
    /// Per-block token budget (guardrailed by [`MAX_BLOCK_TOKEN_BUDGET`]).
    pub budget_tokens: u32,
}

/// Per-tick simulation LLM budget + per-LOD-tier allocation
/// (§7.5:1662-1668). Tokens, not call counts: §7.5 applies §6.6's
/// "budgets are config" principle (:1645-1646) and §6.6 budgets are
/// token budgets (:1300,:1316); codebase precedent `Block.budget_tokens`
/// and `estimate_tokens`. T5's manifest "budget consumed" (§7.5:1674-1675)
/// mirrors the assembly manifest token fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationBudget {
    /// Per-tick total LLM token budget (ceiling: MAX_TICK_TOKEN_BUDGET).
    pub budget_tokens: u32,
    /// LOD tier "player-adjacent — compressed-day pass" (§7.5:1651-1655).
    pub player_adjacent_tokens: u32,
    /// LOD tier "active-thread entities" (§7.5:1656-1658).
    pub active_thread_tokens: u32,
    /// LOD tier "background world" (§7.5:1659-1661).
    pub background_tokens: u32,
}

/// Manual `Default` impl = the single source of the built-in budget
/// values (used by the [`defaults`] module and test fixtures; NOT wired
/// to serde — the field is REQUIRED on [`PromptTemplate`], so legacy rows
/// fall back wholesale via the resolve floor; T4 brief §4). Σ tier
/// defaults == total: internally consistent.
impl Default for SimulationBudget {
    fn default() -> Self {
        Self {
            budget_tokens: DEFAULT_TICK_TOKEN_BUDGET,
            player_adjacent_tokens: DEFAULT_PLAYER_ADJACENT_TOKEN_BUDGET,
            active_thread_tokens: DEFAULT_ACTIVE_THREAD_TOKEN_BUDGET,
            background_tokens: DEFAULT_BACKGROUND_TOKEN_BUDGET,
        }
    }
}

/// One role's prompt template under a config name (§6.2: named templates
/// per role, slots, ordered blocks, injection positions, per-block
/// budgets, profile bindings). A config SET = all role rows under one
/// `config_name` (T2 ruling A3). `content_hash` (sha256 hex) is
/// inspection identity only (D-2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptTemplate {
    /// Selection word segment (`^[a-z][a-z0-9_]*$`; creation enforces).
    pub config_name: String,
    /// The role this template serves (recall-query templates ride
    /// [`Role::Embedding`] until T5 recall lands — T2 ruling A1).
    pub role: Role,
    /// Named placeholders this template uses (⊆ [`SLOT_VOCABULARY`]).
    pub slots: Vec<String>,
    /// Ordered content blocks (array order IS order).
    pub blocks: Vec<Block>,
    /// Optional profile NAME referencing `LlmConfig.profiles` keys
    /// (never inline; default binding = role-wiring `roles` map).
    pub profile: Option<String>,
    /// Per-tick simulation budget (§7.5). Meaningful for `Role::Simulation`;
    /// uniform on all roles (single record shape; T5 reads Simulation only).
    pub simulation_budget: SimulationBudget,
    /// sha256 hex of the canonical content — inspection identity (D-2).
    pub content_hash: String,
}

// --- errors (D-5; hand-rolled, no thiserror — LlmConfigError precedent) ----------

/// Named prompt-config failure modes (closed vocabulary).
#[derive(Debug)]
pub enum PromptConfigError {
    /// Schema/shape failure: bad JSON, unknown field, missing key, or a
    /// row whose stored role/config disagrees with its lookup keys.
    Invalid(String),
    /// A block's budget exceeds [`MAX_BLOCK_TOKEN_BUDGET`] (tuning
    /// guardrail §6.2).
    BudgetOverCeiling {
        /// The offending block id.
        block: String,
        /// The rejected budget.
        budget: u32,
        /// The ceiling it breached.
        ceiling: u32,
    },
    /// A simulation-budget field exceeds its guardrail ceiling (§7.5).
    SimulationBudgetOverCeiling {
        /// The offending field name (`budget_tokens`,
        /// `player_adjacent_tokens`, `active_thread_tokens`, or
        /// `background_tokens`).
        field: String,
        /// The rejected value.
        value: u32,
        /// The ceiling it breached.
        ceiling: u32,
    },
    /// Role text outside [`Role::ALL`] (unknown roles are parse errors —
    /// config.rs:41–42 precedent; this names the offending text).
    UnknownRole {
        /// The offending role text.
        role: String,
    },
    /// Slot outside [`SLOT_VOCABULARY`], or a block slot the template's
    /// `slots` never declares.
    UnknownSlot {
        /// The offending slot name.
        slot: String,
    },
    /// A profile binding names a profile absent from the supplied
    /// [`LlmConfig`] (check runs only when a config is supplied —
    /// models.toml is external user config; runtime resolution is T8).
    ProfileNotFound {
        /// The offending profile name.
        profile: String,
    },
    /// Store-layer failure.
    Store(StoreError),
}

impl fmt::Display for PromptConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m) => write!(f, "invalid prompt config: {m}"),
            Self::BudgetOverCeiling {
                block,
                budget,
                ceiling,
            } => {
                write!(f, "block {block} budget {budget} exceeds ceiling {ceiling}")
            }
            Self::SimulationBudgetOverCeiling {
                field,
                value,
                ceiling,
            } => {
                write!(
                    f,
                    "simulation budget {field} {value} exceeds ceiling {ceiling}"
                )
            }
            Self::UnknownRole { role } => write!(f, "unknown prompt-config role `{role}`"),
            Self::UnknownSlot { slot } => write!(f, "unknown prompt-config slot `{slot}`"),
            Self::ProfileNotFound { profile } => write!(f, "unknown profile `{profile}`"),
            Self::Store(e) => write!(f, "store error: {e}"),
        }
    }
}

impl std::error::Error for PromptConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(e) => Some(e),
            _ => None,
        }
    }
}

// --- token estimation (deterministic; no deps, no clock) -------------------------

/// Deterministic token estimate: `ceil(chars / CHARS_PER_TOKEN)`. Stable
/// across runs (no tokenizer tables/network/clock); adequate for T7
/// budget-fit drops + inspection. Pure fn, golden-string testable.
pub fn estimate_tokens(s: &str) -> u32 {
    let chars = s.chars().count();
    chars.div_ceil(CHARS_PER_TOKEN) as u32
}

// --- inspection manifest (D-6: T2 pins the shape; T7 fills `layer`) --------------

/// One itemized block in an inspection manifest (§6.2 itemized
/// inspection). `layer` = §6.6 stable-top→ephemeral-bottom ordering; T7
/// assigns values (T2 ruling A5 pins the field only — 0 placeholder).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestItem {
    /// Fully-qualified block id `{config}:{role}:{n}` (n = block index).
    pub block_id: String,
    /// The role this block belongs to.
    pub role: Role,
    /// §6.6 layer index (placeholder 0 until T7).
    pub layer: u8,
    /// Injection position.
    pub position: InjectionPosition,
    /// The slot the block fills.
    pub slot: String,
    /// Deterministic estimate of the block text (see [`estimate_tokens`]).
    pub token_estimate: u32,
    /// The block's configured budget.
    pub budget_tokens: u32,
}

/// Itemized inspection manifest for one template (§6.2: per-layer/block
/// token usage). Pure output shape; DOM-free.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptManifest {
    /// The config name the template belongs to.
    pub config_name: String,
    /// The template's content hash (inspection identity).
    pub content_hash: String,
    /// One item per block, in block order.
    pub items: Vec<ManifestItem>,
}

/// Itemize a template into its inspection manifest (D-6). Pure: block
/// order preserved, `block_id` = `{config}:{role}:{n}`, `layer` pinned
/// at 0 until T7 fills values.
pub fn itemize(tpl: &PromptTemplate) -> PromptManifest {
    let items = tpl
        .blocks
        .iter()
        .enumerate()
        .map(|(n, block)| ManifestItem {
            block_id: format!("{}:{}:{n}", tpl.config_name, tpl.role.key()),
            role: tpl.role,
            layer: 0,
            position: block.position,
            slot: block.slot.clone(),
            token_estimate: estimate_tokens(&block.text),
            budget_tokens: block.budget_tokens,
        })
        .collect();
    PromptManifest {
        config_name: tpl.config_name.clone(),
        content_hash: tpl.content_hash.clone(),
        items,
    }
}

// --- guardrails + resolution (D-3/D-5) --------------------------------------------

/// Parse a role's stable snake_case key into the closed enum; anything
/// outside [`Role::ALL`] is [`PromptConfigError::UnknownRole`].
pub(super) fn role_from_key(key: &str) -> Result<Role, PromptConfigError> {
    match key {
        "narration" => Ok(Role::Narration),
        "embedding" => Ok(Role::Embedding),
        "summarization" => Ok(Role::Summarization),
        "scene_tracker" => Ok(Role::SceneTracker),
        "simulation" => Ok(Role::Simulation),
        other => Err(PromptConfigError::UnknownRole {
            role: other.to_string(),
        }),
    }
}

/// Guardrail checks for tuning (§6.2 "tune within guardrails"; D-5):
/// budget ceiling → slot whitelist → profile existence. `layer`/position
/// validity rides serde (closed enum, `deny_unknown_fields`). Role
/// membership in [`Role::ALL`] is type-guaranteed here; string entry
/// points parse via [`role_from_key`]. Profile check runs ONLY when an
/// [`LlmConfig`] is supplied (models.toml is external user config);
/// runtime resolution stays T8.
fn validate_template(
    tpl: &PromptTemplate,
    llm: Option<&LlmConfig>,
) -> Result<(), PromptConfigError> {
    // 1. Budget ceiling.
    for block in &tpl.blocks {
        if block.budget_tokens > MAX_BLOCK_TOKEN_BUDGET {
            return Err(PromptConfigError::BudgetOverCeiling {
                block: block.id.clone(),
                budget: block.budget_tokens,
                ceiling: MAX_BLOCK_TOKEN_BUDGET,
            });
        }
    }
    // 1b. Simulation budget ceilings (T4, §7.5): tick total first, then
    //     each LOD tier allocation. No sum guard (Σ tiers vs total): the
    //     total is T5's hard cap — Σ > total is legal and the total binds
    //     first (§7.5:1669-1673 overflow/demotion is T5's job).
    if tpl.simulation_budget.budget_tokens > MAX_TICK_TOKEN_BUDGET {
        return Err(PromptConfigError::SimulationBudgetOverCeiling {
            field: "budget_tokens".to_string(),
            value: tpl.simulation_budget.budget_tokens,
            ceiling: MAX_TICK_TOKEN_BUDGET,
        });
    }
    for (field, value) in [
        (
            "player_adjacent_tokens",
            tpl.simulation_budget.player_adjacent_tokens,
        ),
        (
            "active_thread_tokens",
            tpl.simulation_budget.active_thread_tokens,
        ),
        ("background_tokens", tpl.simulation_budget.background_tokens),
    ] {
        if value > MAX_TIER_TOKEN_BUDGET {
            return Err(PromptConfigError::SimulationBudgetOverCeiling {
                field: field.to_string(),
                value,
                ceiling: MAX_TIER_TOKEN_BUDGET,
            });
        }
    }
    // 2. Role/slot whitelist: declared slots ⊆ vocabulary; every block
    //    slot must be declared by the template (and thus in-vocab).
    for slot in &tpl.slots {
        if !SLOT_VOCABULARY.contains(&slot.as_str()) {
            return Err(PromptConfigError::UnknownSlot { slot: slot.clone() });
        }
    }
    for block in &tpl.blocks {
        if !tpl.slots.iter().any(|s| s == &block.slot) {
            return Err(PromptConfigError::UnknownSlot {
                slot: block.slot.clone(),
            });
        }
    }
    // 3. Profile-exists (only with a config supplied).
    if let Some(llm) = llm
        && let Some(profile) = &tpl.profile
        && !llm.profiles.contains_key(profile)
    {
        return Err(PromptConfigError::ProfileNotFound {
            profile: profile.clone(),
        });
    }
    Ok(())
}

/// Resolve the effective template for `(config_name, role)` (D-3): load
/// the override row; absent → default. Present → strict validate
/// (schema via serde, slots ⊆ vocab, budgets ≤ ceiling); ANY failure
/// (missing/corrupt/invalid) → default. Never a hard read error — the
/// default is the floor. SQL-level store failures still surface as
/// [`PromptConfigError::Store`].
pub fn resolve(
    store: &crate::store::Store,
    config_name: &str,
    role: Role,
) -> Result<PromptTemplate, PromptConfigError> {
    let fallback = defaults::default_for(config_name, role);
    match dal::get_override(store, config_name, role) {
        Ok(Some(tpl)) => match validate_template(&tpl, None) {
            Ok(()) => Ok(tpl),
            // Invalid guardrails (over ceiling / unknown slot) → default.
            Err(_) => Ok(fallback),
        },
        Ok(None) => Ok(fallback),
        // Row-level failures (corrupt JSON, typed-wrong cell, bad role
        // text) are the floor case → default. SQL-level store failures
        // propagate.
        Err(e @ PromptConfigError::Store(_)) => Err(e),
        Err(_) => Ok(fallback),
    }
}

/// Materialize the built-in default templates at campaign creation
/// (D-4): one default row per [`Role::ALL`] under the selected
/// `config_name`. Creation runs once per story (identity = branch), so
/// plain inserts; DDL stays `IF NOT EXISTS` and also rides the store
/// lifecycle `ensure_tables` chain.
pub fn materialize_defaults(
    store: &crate::store::Store,
    config_name: &str,
) -> Result<(), PromptConfigError> {
    dal::ensure_tables(store)?;
    for tpl in defaults::default_templates(config_name) {
        dal::insert_default_row(store, &tpl)?;
    }
    Ok(())
}
