//! Built-in default prompt templates (§6.2; task 0009-T2 D-2): code
//! constants — single version, NO edit history (user ruling 2026-12-13
//! amending spec "versioned"). No content files, no version column, no
//! history table; pack-defined configs are future work (0009:61). Each
//! default carries a `content_hash` (sha256 hex over canonical content)
//! for inspection identity only (baseline.rs hash precedent).

use crate::llm::config::Role;
use crate::prompt_config::{Block, InjectionPosition, PromptTemplate, SimulationBudget};

/// Build one default block (terse constructor — defaults are constants).
fn blk(id: &str, position: InjectionPosition, slot: &str, text: &str, budget: u32) -> Block {
    Block {
        id: id.to_string(),
        position,
        slot: slot.to_string(),
        text: text.to_string(),
        budget_tokens: budget,
    }
}

/// Canonical-content sha256 (inspection identity, D-2): hashes
/// (config_name, role, slots, blocks, profile) — deterministic JSON.
fn content_hash(
    config_name: &str,
    role: Role,
    slots: &[String],
    blocks: &[Block],
    profile: &Option<String>,
) -> String {
    let canonical = serde_json::to_string(&(config_name, role, slots, blocks, profile))
        .expect("canonical template serialization");
    crate::campaign::sha256_hex(canonical.as_bytes())
}

/// The built-in default template for one role under `config_name`
/// (D-2). Default profile binding = role-wiring `roles` map, so
/// `profile` is None. Slot vocabulary per §6.2 L1155–57; recall-query
/// templates ride [`Role::Embedding`] until T5 (T2 ruling A1).
pub(super) fn default_for(config_name: &str, role: Role) -> PromptTemplate {
    let (slots, blocks): (Vec<&str>, Vec<Block>) = match role {
        Role::Narration => (
            vec!["rules", "pc_state"],
            vec![
                blk(
                    "narration_core",
                    InjectionPosition::PreHistory,
                    "rules",
                    "You narrate. Obey the world rules: {rules}",
                    1024,
                ),
                blk(
                    "narration_final",
                    InjectionPosition::PostHistoryFinalInstructions,
                    "pc_state",
                    "Continue the story. Player state: {pc_state}",
                    512,
                ),
            ],
        ),
        Role::Embedding => (
            vec!["lore"],
            vec![blk(
                "recall_query",
                InjectionPosition::PreHistory,
                "lore",
                "Encode the recall query against lore: {lore}",
                256,
            )],
        ),
        Role::Summarization => (
            vec!["scene_tracker", "pc_state"],
            vec![
                blk(
                    "summarize_core",
                    InjectionPosition::PreHistory,
                    "scene_tracker",
                    "Summarize. Scene tracker: {scene_tracker}",
                    1024,
                ),
                blk(
                    "summarize_final",
                    InjectionPosition::PostHistoryFinalInstructions,
                    "pc_state",
                    "Keep the summary current. Player state: {pc_state}",
                    512,
                ),
            ],
        ),
        Role::SceneTracker => (
            vec!["scene_tracker", "pc_state"],
            vec![
                blk(
                    "scene_tracker_core",
                    InjectionPosition::PreHistory,
                    "scene_tracker",
                    "Track the scene. State: {scene_tracker}",
                    768,
                ),
                blk(
                    "scene_tracker_final",
                    InjectionPosition::PostHistoryFinalInstructions,
                    "pc_state",
                    "Update tracking. Player state: {pc_state}",
                    256,
                ),
            ],
        ),
        Role::Simulation => (
            vec!["rules", "calendar_date", "pc_state"],
            vec![
                blk(
                    "simulation_core",
                    InjectionPosition::PreHistory,
                    "rules",
                    "Simulate the world. Rules: {rules}",
                    1024,
                ),
                blk(
                    "simulation_date",
                    InjectionPosition::PreHistory,
                    "calendar_date",
                    "Current date: {calendar_date}",
                    128,
                ),
                blk(
                    "simulation_final",
                    InjectionPosition::PostHistoryFinalInstructions,
                    "pc_state",
                    "Advance simulation. Player state: {pc_state}",
                    512,
                ),
            ],
        ),
    };
    let slots: Vec<String> = slots.into_iter().map(str::to_string).collect();
    let profile: Option<String> = None;
    let content_hash = content_hash(config_name, role, &slots, &blocks, &profile);
    PromptTemplate {
        config_name: config_name.to_string(),
        role,
        slots,
        blocks,
        profile,
        // Uniform on EVERY role (single record shape; T5 reads Simulation
        // only). content_hash inputs unchanged — the budget is a tuning
        // knob, not prompt content (T4 §5).
        simulation_budget: SimulationBudget::default(),
        content_hash,
    }
}

/// All built-in defaults, one per [`Role::ALL`] in declaration order
/// (a config SET = all role rows under one name — T2 ruling A3).
pub(super) fn default_templates(config_name: &str) -> Vec<PromptTemplate> {
    Role::ALL
        .iter()
        .map(|role| default_for(config_name, *role))
        .collect()
}
