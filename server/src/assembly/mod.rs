//! §6.6 layered context assembly (task 0009-T7): three layers —
//! stable rules (T2 template blocks), memory snapshot (T6 tier 2/3
//! summaries + T5 ranked recall items), per-turn state (tracker
//! handoff + authoritative state verbatim) — composed stable-top →
//! ephemeral-bottom with config-derived token budgets (gs:1297-1328).
//!
//! Pure-vs-I/O split (D-6): [`assemble`] is the pure core (no
//! store/clock/network); [`assemble_for_turn`] is the thin I/O seam
//! (template resolve + tier-summary reads, then the pure core) and
//! writes nothing. Assembly is a §9 stage: [`assemble_pass`] ships
//! `Stage { name: "assemble" }` over [`Pass`] (gs:1325); no new Effect
//! variant — the prompt rides the pass context (A4).
//!
//! Visibility (§1.6, D-4): [`AssemblyInputs::audience`] is carried for
//! future tagged inputs — today every input is untagged and passes
//! through unchanged (T7 ruling A6). SummaryRecord carries NO
//! visibility field (memory/types.rs:74-90) — tier digests are
//! GM-facing by construction (§6.5) — so the
//! [`Visibility::visible_to_audience`] filter activates only when
//! records gain tags. Default audience = Gm (sees all).
//!
//! RE-FIRE awareness (obligation 4): compaction re-fires (2→3 tier
//! promotion) are T6's transition — T7 only READS tier rows and lists
//! would-compress items in the manifest `dropped` list; a re-fire
//! changes what [`crate::memory::get_summaries`] returns on the next
//! assembly, and the dedup contract is the summaries table PK
//! (`summary_id`): re-promotion supersedes in place, so assembly never
//! sees duplicate ids (no compaction/ edits needed).

use crate::flow::{Effect, FlowError, Pass, Stage};
use crate::memory::{self, SummaryRecord};
use crate::prompt_config;
use crate::store::Store;

mod assemble;
mod budget;
mod error;
mod types;

pub use assemble::assemble;
pub use budget::{layer_budgets, slot_layer, total_budget};
pub use error::AssemblyError;
pub use types::{
    AssembledPrompt, AssemblyInputs, AssemblyManifest, AuthoritativeItem, DataManifestItem, Layer,
    LayerSection, LayeredInput, RecallItem,
};

/// The §9 stage name (failure reports name it, §9.1).
pub const ASSEMBLE_STAGE: &str = "assemble";

/// Pass context for [`assemble_pass`]: store + inputs in, assembled
/// output out (A4: the prompt/manifest ride the context, not Effects).
pub struct AssemblyContext<'a> {
    /// The campaign store (read-only for assembly: D-6 writes nothing).
    pub store: &'a Store,
    /// The caller-supplied assembly bundle.
    pub inputs: AssemblyInputs,
    /// Filled by the stage; `None` before the stage runs.
    pub assembled: Option<AssembledPrompt>,
}

/// The thin I/O seam (D-6): resolve the template (T2), read tier 2/3
/// summaries with the pass-in scope (obligation 2: scope is a parameter,
/// `None` = every scope), then run the pure core. Writes NOTHING — no
/// `Effect::StoreWrite`, no effect bridge (0009:421-423).
pub fn assemble_for_turn(
    store: &Store,
    inputs: &AssemblyInputs,
) -> Result<AssembledPrompt, AssemblyError> {
    let template = prompt_config::resolve(store, &inputs.config_name, inputs.role)?;
    let mut summaries: Vec<SummaryRecord> = Vec::new();
    for tier in [2_i64, 3] {
        let rows = memory::get_summaries(store, tier, inputs.scope.as_deref())?;
        summaries.extend(rows);
    }
    assemble(&LayeredInput {
        template,
        inputs: inputs.clone(),
        summaries,
    })
}

// --- §9 stage adapter (D-5; gs:1325) -----------------------------------------------

/// The stage body: run [`assemble_for_turn`], park the result in the
/// context. Effects: none — A4 (no new Effect variant; the prompt rides
/// the context). Failures map to the named-step pattern (§9.1).
fn assemble_stage<'a>(
    ctx: &AssemblyContext<'a>,
) -> Result<(AssemblyContext<'a>, Vec<Effect>), FlowError> {
    match assemble_for_turn(ctx.store, &ctx.inputs) {
        Ok(prompt) => Ok((
            AssemblyContext {
                store: ctx.store,
                inputs: ctx.inputs.clone(),
                assembled: Some(prompt),
            },
            Vec::new(),
        )),
        Err(e) => Err(FlowError::StageFailed {
            step: ASSEMBLE_STAGE,
            message: e.to_string(),
        }),
    }
}

/// Build the §9 assembly pass: one named stage over
/// [`AssemblyContext`]; the caller runs it via [`crate::flow::run`].
pub fn assemble_pass<'a>() -> Pass<AssemblyContext<'a>> {
    Pass {
        name: ASSEMBLE_STAGE,
        stages: vec![Stage {
            name: ASSEMBLE_STAGE,
            run: assemble_stage,
        }],
    }
}
