//! Token-budget derivation + budget-fit drops (t7-brief D-3).
//!
//! Budgets are config, never code (0009:133; gs:1316-1318): per-block
//! [`Block::budget_tokens`](crate::prompt_config::Block) is the only
//! configured budget; the per-layer budget is DERIVED as the sum of the
//! block budgets mapped to that layer (A2 — T2 has no per-layer field).
//! The fit target is the derived TOTAL (Σ all block budgets): overflow
//! drops lowest-salience whole items in layer order L3 → L2 → L1
//! (gs:1300-1302,:1306,:1318-1320), never mid-item truncation.

use std::collections::BTreeMap;

use crate::prompt_config::PromptTemplate;

use super::types::Layer;

/// Slot → layer mapping (D-2): rules/lore → L1; pc_state/scene_tracker/
/// calendar_date → L3. The slot vocabulary is closed
/// ([`SLOT_VOCABULARY`](crate::prompt_config::SLOT_VOCABULARY)) at those
/// five names, so L2 is data-sourced (summaries + recall items), not
/// slot-sourced; any future slot not named here lands in L2.
pub fn slot_layer(slot: &str) -> Layer {
    match slot {
        "rules" | "lore" => Layer::StableRules,
        "pc_state" | "scene_tracker" | "calendar_date" => Layer::PerTurnState,
        _ => Layer::MemorySnapshot,
    }
}

/// A2 derivation: per-layer budget = Σ `budget_tokens` of the blocks
/// mapped to that layer (every layer present, zero when no blocks map).
pub fn layer_budgets(tpl: &PromptTemplate) -> BTreeMap<Layer, u32> {
    let mut out: BTreeMap<Layer, u32> = [
        Layer::StableRules,
        Layer::MemorySnapshot,
        Layer::PerTurnState,
    ]
    .into_iter()
    .map(|layer| (layer, 0_u32))
    .collect();
    for block in &tpl.blocks {
        *out.get_mut(&slot_layer(&block.slot))
            .expect("all layers pre-inserted") += block.budget_tokens;
    }
    out
}

/// The derived TOTAL budget: Σ every block budget (the fit target).
pub fn total_budget(tpl: &PromptTemplate) -> u32 {
    tpl.blocks.iter().map(|b| b.budget_tokens).sum()
}

// --- budget-fit drops (D-3) --------------------------------------------------------

/// One item eligible for budget-fit dropping. Salience ordering is
/// precomputed by the caller (assemble.rs owns the salience rules);
/// `drop_rank` breaks ties WITHIN a layer — lower drops first.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DroppableItem {
    /// Layer the item entered (drives the L3 → L2 → L1 layer order).
    pub layer: Layer,
    /// Deterministic token estimate of the item text as it would be sent.
    pub tokens: u32,
    /// Within-layer drop rank: lower = dropped earlier.
    pub drop_rank: u64,
}

/// Budget-fit outcome: which input indices drop (in drop order) and the
/// residual required tokens afterwards.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FitOutcome {
    /// Input indices to drop, in drop order (whole items only).
    pub dropped: Vec<usize>,
    /// Tokens still required after the drops.
    pub required: u32,
}

/// Layer drop order: L3 first, then L2, then L1 (gs:1300-1302,:1306 —
/// stable rules' "budget consumed last").
fn layer_drop_order(layer: Layer) -> u8 {
    match layer {
        Layer::PerTurnState => 0,
        Layer::MemorySnapshot => 1,
        Layer::StableRules => 2,
    }
}

/// Fit `items` under `budget`: while over budget, drop the
/// lowest-salience droppable (layer order L3 → L2 → L1, then
/// `drop_rank` asc). `reserved` is the never-droppable token total
/// (tracker + authoritative state) — it counts toward `required` and
/// the fit check but is never dropped, so an exhausted droppable set
/// with the remainder still over budget surfaces as `required > budget`
/// (the caller's unfittable-budget error case). Deterministic total
/// order; stable sort keeps equal keys in input order. Never truncates
/// — drops whole items.
pub fn fit(items: &[DroppableItem], reserved: u32, budget: u32) -> FitOutcome {
    let mut required: u32 = reserved + items.iter().map(|i| i.tokens).sum::<u32>();
    if required <= budget {
        return FitOutcome {
            dropped: Vec::new(),
            required,
        };
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| (layer_drop_order(items[i].layer), items[i].drop_rank));
    let mut dropped = Vec::new();
    for i in order {
        if required <= budget {
            break;
        }
        dropped.push(i);
        required -= items[i].tokens;
    }
    FitOutcome { dropped, required }
}
