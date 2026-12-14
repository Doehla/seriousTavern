//! §6.6 pure core (t7-brief D-6): slot fill, layer assembly, budget
//! fit, manifest build. No store/clock/network — unit-testable without
//! a TempStore. The I/O seam ([`assemble_for_turn`](super::assemble_for_turn))
//! resolves the template and reads tier summaries, then calls [`assemble`].

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::prompt_config::{InjectionPosition, PromptTemplate, estimate_tokens, itemize};

use super::budget::{DroppableItem, fit, slot_layer, total_budget};
use super::error::AssemblyError;
use super::types::{
    AssembledPrompt, AssemblyInputs, AssemblyManifest, DataManifestItem, Layer, LayerSection,
    LayeredInput,
};

/// Assemble one prompt: fill slots, compose layers L1 → L2 → L3, fit
/// the derived budget by dropping lowest-salience whole items
/// (L3 → L2 → L1), and build the inspection manifest. Deterministic:
/// same input ⇒ byte-identical output.
pub fn assemble(input: &LayeredInput) -> Result<AssembledPrompt, AssemblyError> {
    let tpl = &input.template;
    let values = fill_slots(tpl, &input.inputs)?;
    let items = build_items(tpl, &input.inputs, &input.summaries, &values)?;

    // Budget fit (D-3): drop lowest-salience whole items until the
    // derived total fits; authoritative state + tracker are NEVER
    // droppable (pin 2), so an exhausted droppable set with the
    // remainder still over budget is the named unfittable case.
    let budget = total_budget(tpl);
    let reserved: u32 = items
        .iter()
        .filter(|i| !i.droppable)
        .map(|i| i.tokens)
        .sum();
    let droppable: Vec<DroppableItem> = items
        .iter()
        .filter(|i| i.droppable)
        .map(|i| DroppableItem {
            layer: i.layer,
            tokens: i.tokens,
            drop_rank: i.drop_rank,
        })
        .collect();
    // Map fit decisions back onto item indices.
    let droppable_idx: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, i)| i.droppable)
        .map(|(n, _)| n)
        .collect();
    let outcome = fit(&droppable, reserved, budget);
    let dropped_items: Vec<usize> = outcome.dropped.iter().map(|&n| droppable_idx[n]).collect();
    if outcome.required > budget {
        return Err(AssemblyError::BudgetUnfittable {
            layer: Layer::PerTurnState,
            required: outcome.required,
            budget,
        });
    }

    Ok(build_output(tpl, &items, &dropped_items))
}

// --- internal item model -------------------------------------------------------------

/// One unit of assembled content (block or data item). `drop_rank`
/// orders drops WITHIN a layer (lower drops first); it is only honored
/// when `droppable`.
struct Item {
    layer: Layer,
    /// Position key for section layout: PreHistory blocks before
    /// PostHistory blocks (gs:1157-1159), then data items in
    /// declaration order. `(position_order, declaration_index)`.
    layout: (u8, usize),
    text: String,
    tokens: u32,
    droppable: bool,
    drop_rank: u64,
    /// `Some` for data-sourced items (manifest `data_items`); `None`
    /// for template blocks (they ride `template_items`).
    data: Option<DataManifestItem>,
}

fn position_order(pos: InjectionPosition) -> u8 {
    match pos {
        InjectionPosition::PreHistory => 0,
        InjectionPosition::PostHistoryFinalInstructions => 1,
    }
}

/// Slot fill (D-2): caller `slot_values` win; automatic sources fill
/// declared-but-unset slots only — `scene_tracker` ← verbatim queued
/// tracker JSON (T4 seam), `calendar_date` ← the pass-in day. A
/// declared slot with no value anywhere is [`AssemblyError::SlotUnfilled`]
/// — assembly refuses rather than guessing.
fn fill_slots(
    tpl: &PromptTemplate,
    inputs: &AssemblyInputs,
) -> Result<BTreeMap<String, String>, AssemblyError> {
    let mut values = inputs.slot_values.clone();
    if tpl.slots.iter().any(|s| s == "scene_tracker")
        && !values.contains_key("scene_tracker")
        && let Some(qt) = &inputs.queued_tracker
    {
        let json = serde_json::to_string(qt).expect("QueuedTracker serialization is total");
        values.insert("scene_tracker".to_string(), json);
    }
    if tpl.slots.iter().any(|s| s == "calendar_date") && !values.contains_key("calendar_date") {
        values.insert("calendar_date".to_string(), format!("day {}", inputs.day));
    }
    for slot in &tpl.slots {
        if !values.contains_key(slot) {
            return Err(AssemblyError::SlotUnfilled { slot: slot.clone() });
        }
    }
    Ok(values)
}

/// Build every item in send order: template blocks (L1/L3 by slot),
/// then L2 data (summaries in read order, then recall items), then L3
/// data (tracker, authoritative). Drop ranks encode the salience rules
/// (D-3): scored recall items sort by score asc with `(kind, id)` desc
/// tie-break (reverse of the T5 keep order); unscored items (blocks,
/// summaries) use the reverse-declared-order proxy — and within L2 the
/// proxy group drops before the scored group (weaker salience evidence).
fn build_items(
    tpl: &PromptTemplate,
    inputs: &AssemblyInputs,
    summaries: &[crate::memory::SummaryRecord],
    values: &BTreeMap<String, String>,
) -> Result<Vec<Item>, AssemblyError> {
    let mut items: Vec<Item> = Vec::new();

    // --- template blocks (L1 / L3 by slot→layer mapping) -------------------
    // Two passes so the proxy drop rank (reverse declared order within
    // the layer: block idx desc — later blocks drop first) knows each
    // layer's final block count.
    let mut per_layer_count: BTreeMap<Layer, usize> = BTreeMap::new();
    for block in &tpl.blocks {
        *per_layer_count.entry(slot_layer(&block.slot)).or_default() += 1;
    }
    let mut per_layer_pos: BTreeMap<Layer, usize> = BTreeMap::new();
    for (n, block) in tpl.blocks.iter().enumerate() {
        let layer = slot_layer(&block.slot);
        let pos = *per_layer_pos.entry(layer).or_default();
        *per_layer_pos.get_mut(&layer).expect("entry created above") += 1;
        let mut text = block.text.clone();
        for slot in &tpl.slots {
            let value = values.get(slot).expect("fill_slots validated every slot");
            text = text.replace(&format!("{{{slot}}}"), value);
        }
        let tokens = estimate_tokens(&text);
        items.push(Item {
            layer,
            layout: (position_order(block.position), n),
            text,
            tokens,
            droppable: true,
            drop_rank: u64::try_from(per_layer_count[&layer] - 1 - pos).expect("counts fit u64"),
            data: None,
        });
    }
    // --- L2 summaries (tier 2/3 rows, read order: tier 2 then tier 3) ------
    // Unscored ⇒ proxy drop order = reverse declared order (summary_id
    // desc: highest id drops first), ranks 0..n_sum-1 so the whole
    // proxy group drops before scored recall items within L2.
    let n_sum = summaries.len();
    for (i, summary) in summaries.iter().enumerate() {
        let tokens = estimate_tokens(&summary.content);
        items.push(Item {
            layer: Layer::MemorySnapshot,
            layout: (2, i),
            text: summary.content.clone(),
            tokens,
            droppable: true,
            drop_rank: u64::try_from(n_sum - 1 - i).expect("counts fit u64"),
            data: Some(DataManifestItem {
                layer: Layer::MemorySnapshot,
                source_ids: summary.source_ids.clone(),
                token_estimate: tokens,
                dropped: false,
            }),
        });
    }

    // --- L2 recall items (scored: score asc, (kind, id) desc tie-break) ----
    let recall = &inputs.recall_items;
    let mut recall_order: Vec<usize> = (0..recall.len()).collect();
    recall_order.sort_by(
        |&a, &b| match recall[a].score.partial_cmp(&recall[b].score) {
            Some(Ordering::Equal) | None => {
                // Tie-break: reverse of the T5 keep order — the larger
                // `(kind, id)` drops first (keep order is asc).
                let ka = (recall[a].unit_kind.as_str(), recall[a].id.as_str());
                let kb = (recall[b].unit_kind.as_str(), recall[b].id.as_str());
                kb.cmp(&ka)
            }
            Some(other) => other,
        },
    );
    for (rank, &ri) in recall_order.iter().enumerate() {
        let item = &recall[ri];
        let text = format!("{}:{}", item.unit_kind.as_str(), item.id);
        let tokens = estimate_tokens(&text);
        items.push(Item {
            layer: Layer::MemorySnapshot,
            layout: (2, n_sum + ri),
            text,
            tokens,
            droppable: true,
            drop_rank: u64::try_from(n_sum + rank).expect("counts fit u64"),
            data: Some(DataManifestItem {
                layer: Layer::MemorySnapshot,
                source_ids: item.provenance.clone(),
                token_estimate: tokens,
                dropped: false,
            }),
        });
    }

    // --- L3 tracker handoff (verbatim, never droppable) ---------------------
    let mut layout_seq = n_sum + recall.len();
    if let Some(qt) = &inputs.queued_tracker {
        let json = serde_json::to_string(qt).expect("QueuedTracker serialization is total");
        let tokens = estimate_tokens(&json);
        items.push(Item {
            layer: Layer::PerTurnState,
            layout: (2, layout_seq),
            text: json,
            tokens,
            droppable: false,
            drop_rank: 0,
            data: Some(DataManifestItem {
                layer: Layer::PerTurnState,
                source_ids: vec![qt.pass_id.clone()],
                token_estimate: tokens,
                dropped: false,
            }),
        });
        layout_seq += 1;
    }

    // --- L3 authoritative state (verbatim, never droppable) -----------------
    for auth in &inputs.authoritative {
        let tokens = estimate_tokens(&auth.text);
        items.push(Item {
            layer: Layer::PerTurnState,
            layout: (2, layout_seq),
            text: auth.text.clone(),
            tokens,
            droppable: false,
            drop_rank: 0,
            data: Some(DataManifestItem {
                layer: Layer::PerTurnState,
                source_ids: vec![auth.id.clone()],
                token_estimate: tokens,
                dropped: false,
            }),
        });
        layout_seq += 1;
    }

    Ok(items)
}

// --- output + manifest (D-3 A5/A7; gs:1321-1324) ------------------------------------

/// Build the assembled output: three layer sections (always present,
/// L1 → L2 → L3; empty text ⇒ nothing sent) + the inspection manifest.
/// `template_items` fill T2's `layer` placeholder (A5) and carry the
/// FILLED-text estimate ("exactly as sent", gs:1321-1322); slot-fill
/// overflow rides through as `token_estimate > budget_tokens` — never
/// truncated (A7). Dropped data items stay listed with `dropped: true`.
fn build_output(tpl: &PromptTemplate, items: &[Item], dropped: &[usize]) -> AssembledPrompt {
    let is_dropped = |n: usize| dropped.contains(&n);

    let mut sections = Vec::new();
    for layer in [
        Layer::StableRules,
        Layer::MemorySnapshot,
        Layer::PerTurnState,
    ] {
        let mut idxs: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, i)| i.layer == layer)
            .map(|(n, _)| n)
            .collect();
        idxs.sort_by_key(|&n| items[n].layout);
        let text: Vec<&str> = idxs
            .iter()
            .filter(|&&n| !is_dropped(n))
            .map(|&n| items[n].text.as_str())
            .collect();
        sections.push(LayerSection {
            layer,
            text: text.join("\n"),
        });
    }

    let inspected = itemize(tpl);
    // Block items were pushed first, in declaration order: `items[n]`
    // is block `n`, carrying the filled text + its estimate.
    let template_items = inspected
        .items
        .into_iter()
        .enumerate()
        .map(|(n, mut mitem)| {
            mitem.layer = slot_layer(&tpl.blocks[n].slot).as_u8();
            mitem.token_estimate = items[n].tokens;
            mitem
        })
        .collect();
    let data_items: Vec<DataManifestItem> = items
        .iter()
        .enumerate()
        .filter_map(|(n, item)| {
            item.data.as_ref().map(|d| DataManifestItem {
                dropped: is_dropped(n),
                ..d.clone()
            })
        })
        .collect();

    AssembledPrompt {
        sections,
        manifest: AssemblyManifest {
            config_name: inspected.config_name,
            content_hash: inspected.content_hash,
            template_items,
            data_items,
        },
    }
}
