//! §6.6 assembly record shapes (t7-brief "Public API shape"): the layer
//! enum, the caller-supplied input bundle, and the assembled output with
//! its inspection manifest. Pure data — no store/clock/network.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::llm::config::Role;
use crate::memory::UnitKind;
use crate::pipeline::QueuedTracker;
use crate::prompt_config::PromptTemplate;
use crate::visibility::Visibility;

/// The three §6.6 context layers, stable-top → ephemeral-bottom
/// (gs:1299-1300). Ordering derives from declaration order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// L1 stable rules: prompt-config template blocks (rules/lore).
    StableRules = 1,
    /// L2 memory snapshot: tier 2/3 summaries + ranked recall items.
    MemorySnapshot = 2,
    /// L3 per-turn state: tracker handoff + authoritative state verbatim.
    PerTurnState = 3,
}

impl Layer {
    /// The stable §6.6 index (1/2/3) — manifest `layer` values.
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Deterministic display name (error messages / inspection).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StableRules => "stable_rules",
            Self::MemorySnapshot => "memory_snapshot",
            Self::PerTurnState => "per_turn_state",
        }
    }
}

/// One ranked recall item entering L2 — [`RankedItem`]
/// (`recall::types`) compatible (t7-brief A3: local until T5 surfaces
/// merge; `unit.kind`/`unit.id` flatten to `unit_kind`/`id`, bucket is
/// not part of the assembly contract).
#[derive(Clone, PartialEq, Debug)]
pub struct RecallItem {
    /// Which memory table the unit lives in.
    pub unit_kind: UnitKind,
    /// The unit id within that kind (lore id, summary id, …).
    pub id: String,
    /// Retrieval score — the L2 salience signal for drop ordering.
    pub score: f64,
    /// Provenance ids (manifest `source_ids`).
    pub provenance: Vec<String>,
}

/// One caller-authoritative state item (PCs, inventory, time/date,
/// today's events) — verbatim, never fuzzy, NEVER droppable
/// (gs:1314-1315; gs:1036-1038).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct AuthoritativeItem {
    /// Stable item id (manifest `source_ids`).
    pub id: String,
    /// The state text, sent byte-identical.
    pub text: String,
}

/// Everything the caller supplies for one assembly (t7-brief D-5/D-6).
/// No serde derive: [`UnitKind`] is a hand-rolled closed enum (no
/// serde); assembly is in-process data, not a wire format.
#[derive(Clone, PartialEq, Debug)]
pub struct AssemblyInputs {
    /// Prompt-config selection word segment (§6.2).
    pub config_name: String,
    /// Role whose template row is resolved (default: [`Role::Narration`]).
    pub role: Role,
    /// §1.6 audience filter (default: [`Visibility::Gm`] — sees all).
    pub audience: Visibility,
    /// In-game day (pass-injected, never wall clock); automatic
    /// `calendar_date` slot source.
    pub day: i64,
    /// Scene scope narrowing the tier-summary read (obligation 2:
    /// pass-in parameter; `None` = every scope of the tier).
    pub scope: Option<String>,
    /// Slot values filling `{slot}` placeholders; automatic sources
    /// (`scene_tracker`, `calendar_date`) fill only when absent here.
    pub slot_values: BTreeMap<String, String>,
    /// Prior-turn tracker handoff (T4 seam, A2): injected verbatim into
    /// L3; `None` ⇒ absent (turn 1).
    pub queued_tracker: Option<QueuedTracker>,
    /// Authoritative state, verbatim and never droppable.
    pub authoritative: Vec<AuthoritativeItem>,
    /// T5 ranked recall items entering L2 (A3-compatible shape).
    pub recall_items: Vec<RecallItem>,
}

/// The pure core's input bundle (D-6): resolved template + caller
/// inputs + the tier summaries the I/O layer read. No store/clock.
#[derive(Clone, PartialEq, Debug)]
pub struct LayeredInput {
    /// Resolved prompt template ([`prompt_config::resolve`](crate::prompt_config::resolve)).
    pub template: PromptTemplate,
    /// The caller-supplied bundle.
    pub inputs: AssemblyInputs,
    /// Tier 2/3 summary rows (read order: tier 2 then tier 3, each
    /// `summary_id` asc — [`get_summaries`](crate::memory::get_summaries)).
    pub summaries: Vec<crate::memory::SummaryRecord>,
}

// --- assembled output + inspection manifest (D-3/D-6; gs:1321-1324) ----------------

/// One assembled layer section: the text sent for that layer, in
/// stable-top → ephemeral-bottom order.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct LayerSection {
    /// Which layer this section is.
    pub layer: Layer,
    /// The section text (items joined by `"\n"`; empty ⇒ nothing sent).
    pub text: String,
}

/// One data-sourced item in the inspection manifest (A5 split: template
/// blocks ride [`ManifestItem`](crate::prompt_config::ManifestItem);
/// data items — summaries, recall refs, tracker, authoritative — ride
/// this shape). `dropped` records budget-fit drops: "exactly as sent"
/// minus the dropped (gs:1321-1322).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct DataManifestItem {
    /// Layer the item entered.
    pub layer: Layer,
    /// Provenance/identity ids (summary source_ids, recall provenance,
    /// authoritative id, tracker pass_id).
    pub source_ids: Vec<String>,
    /// Deterministic estimate of the item text as sent.
    pub token_estimate: u32,
    /// True when budget-fit dropped the item (never mid-item truncation).
    pub dropped: bool,
}

/// The §6.6 inspection manifest: per layer/block token usage, exactly
/// as sent (gs:1321-1324; 0009:134-136).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct AssemblyManifest {
    /// The config name the template belongs to.
    pub config_name: String,
    /// The template's content hash (inspection identity).
    pub content_hash: String,
    /// One item per template block (T2 itemize shape, `layer` FILLED —
    /// T7 fills what T2 pinned at 0, A5).
    pub template_items: Vec<crate::prompt_config::ManifestItem>,
    /// One item per data-sourced item, in send order, with drop flags.
    pub data_items: Vec<DataManifestItem>,
}

/// The assembled prompt: ordered layer sections + inspection manifest
/// (D-5: plain data — T8 consumes it; no transport, no pass rewiring).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AssembledPrompt {
    /// Layer sections, L1 → L2 → L3 (all three always present; empty
    /// text ⇒ nothing sent for that layer).
    pub sections: Vec<LayerSection>,
    /// The inspection manifest.
    pub manifest: AssemblyManifest,
}
