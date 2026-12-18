//! Character record types (§4.1): [`Provenance`] and [`CharacterRecord`],
//! the read shape composed from the single `characters` table (task
//! 0007-T2). Module-local `Provenance` mirrors [`crate::rules`] — the two
//! layers (baseline archetypes vs campaign records) stay distinguishable.

use crate::shared::ids::EntityId;

// --- enums (bare lowercase TEXT in storage; parse/as_str helpers) ------------

/// Content provenance (§4.1/§1.3): baseline archetype vs campaign-created
/// record — the lore static/evolving-tier analogy. Mirrors
/// [`crate::rules::Provenance`] (module-local by design: each subsystem
/// owns its marker vocabulary; the stored TEXT forms match).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Provenance {
    /// Shipped with the baseline: immutable, read-only content
    /// materialized into stories at creation (§1.3). Not a mutable
    /// record — content, like baseline rule modules.
    Baseline,
    /// Campaign-created: the single canonical mutable record for that
    /// character in that game (§4.1 "one record, no dual records").
    Campaign,
}

impl Provenance {
    /// Parse the stored TEXT form (`baseline`/`campaign`); `None` for
    /// unknown strings (callers own strictness — rules/LoreTier pattern).
    pub fn parse(raw: &str) -> Option<Provenance> {
        match raw {
            "baseline" => Some(Provenance::Baseline),
            "campaign" => Some(Provenance::Campaign),
            _ => None,
        }
    }

    /// The stored TEXT form (bare lowercase).
    pub fn as_str(self) -> &'static str {
        match self {
            Provenance::Baseline => "baseline",
            Provenance::Campaign => "campaign",
        }
    }
}

// --- record type ---------------------------------------------------------------

/// One character record (§4.1): the read shape of a `characters` row.
///
/// # Composition (§4.1 layering)
///
/// A campaign row's [`archetype_ref`](Self::archetype_ref) pointing at a
/// live baseline archetype makes reads compose the two tiers: immutable
/// field groups come from the archetype, campaign-stored body keys
/// override, and `secrets` concatenate archetype-then-campaign (shallow
/// merge at the top-level JSON key level). [`body`](Self::body) is the
/// COMPOSED view when a ref resolves; the stored row keeps no duplicate
/// copies (§1.1). Baseline rows and standalone campaign rows (ref NULL)
/// read back exactly as stored.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CharacterRecord {
    /// The character's `char.*` id (§1.2 validated newtype; PK).
    pub id: EntityId,
    /// Human-readable label (declared data, free text).
    pub label: String,
    /// Grammar-only open kind (`npc`/`pc` per baseline, §4.1): a
    /// §1.2 word segment, equal to the id's kind segment.
    pub kind: String,
    /// Baseline archetype vs campaign record (§4.1 two layers).
    pub provenance: Provenance,
    /// The baseline archetype this campaign record references by stable
    /// id (§4.1 references-not-duplication); NULL for standalone
    /// campaign-created characters and baseline rows themselves.
    pub archetype_ref: Option<EntityId>,
    /// Body as JSON: field groups per the §4.1 table (`basics`,
    /// `appearance_short`, `appearance_long`, `attire`, `personality`,
    /// `speech`, `interests`, `background`, `secrets`). Composed view
    /// when `archetype_ref` resolves (see struct docs).
    pub body: serde_json::Value,
    /// Current location: a `scope.*` instance id (§3.3 anchoring);
    /// NULL when unset.
    pub location: Option<EntityId>,
    /// Health/conditions as free-form JSON; NULL when unset.
    pub health: Option<serde_json::Value>,
    /// Status flags: a JSON array of strings; NULL when unset.
    pub status_flags: Option<Vec<String>>,
    /// Stat state: JSON object mapping `rule.tracker.*` ids to numbers
    /// (§4.1; present when a rule module is selected). Empty object
    /// when no rule module is selected.
    pub stats: serde_json::Value,
    /// Avatar assignment (§4.5): the bare content hash (64-char
    /// lowercase hex sha256) of the representative image asset at the
    /// shared asset root; `None` = unassigned. Assignment is a store
    /// record — pixels live on disk, hash-keyed (decision log
    /// 2026-12-12); the presentation layer resolves `<hash>.*`.
    pub avatar_ref: Option<String>,
    /// Portrait assignment (§4.5): same content-hash mechanism as
    /// [`avatar_ref`](Self::avatar_ref) — the image the UI shows next
    /// to spoken text; `None` = unassigned.
    pub portrait_ref: Option<String>,
    /// Voice-sample assignment (§4.6): the content hashes of the
    /// authored example-dialogue files belonging to this character, in
    /// a JSON array. Order is preserved verbatim (no ordering
    /// semantics in the spec); duplicates are allowed (org-membership
    /// precedent); empty = no samples. Retrieved on appearance by the
    /// §6 recall pipeline (Phase 5+) — never context-hot, never
    /// authoritative; the assignment itself lives HERE on the
    /// character record ("assignment-as-state").
    pub voice_refs: Vec<String>,
}
