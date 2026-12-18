//! Organization record types (§4.3): [`Provenance`] and [`Org`], plus the
//! typed `structure` / `cohesion_inputs` blobs — the read shape of a
//! single `orgs` table row (task 0007-T4). Module-local `Provenance`
//! mirrors [`crate::characters`] — the third precedent after
//! `rules/types.rs` and `chronicle/provenance.rs` (module-owned
//! duplication IS the established pattern — do not unify).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::shared::ids::EntityId;
use crate::shared::visibility::Visibility;

// NOTE: the crate-wide `EntityId` serde impl (NIT-1) now lives in
// `crate::shared::ids::identity` — the type's natural home (T5 relocation).

// --- enums (bare lowercase TEXT in storage; parse/as_str helpers) ------------

/// Content provenance (§4.3/§1.3): baseline org archetype vs campaign-created
/// record — the characters two-layer analogy. Mirrors
/// [`crate::characters::Provenance`] (module-local by design: each
/// subsystem owns its marker vocabulary; the stored TEXT forms match).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Provenance {
    /// Shipped with the baseline: immutable, read-only content
    /// materialized into stories at creation (§1.3). Not a mutable
    /// record — content, like baseline rule modules/character archetypes.
    Baseline,
    /// Campaign-created: the single canonical mutable record for that
    /// organization in that game (§4.3; characters "one record, no dual
    /// records" analogy).
    Campaign,
}

impl Provenance {
    /// Parse the stored TEXT form (`baseline`/`campaign`); `None` for
    /// unknown strings (callers own strictness — characters/rules pattern).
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

// --- typed blobs (structure / cohesion_inputs; §4.3/D3) --------------------------

/// One stock entry of [`CohesionInputs`]: an `item.catalog.*` ref + a
/// quantity. The ref is write-gated to a LIVE `item_catalog` row since
/// T5 (prefix + existence; the T4 grammar-only seam flipped with the
/// items module). `qty` is an integer ≥ 0 (write-gated at T4).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct StockItem {
    /// The stocked item ref (JSON key `ref` — a Rust keyword, hence the
    /// rename); `item.catalog.*` prefix + LIVE catalog row by write
    /// gate (since T5).
    #[serde(rename = "ref")]
    pub item_ref: EntityId,
    /// Stock quantity (integer ≥ 0, write-gated).
    pub qty: i64,
}

/// Cohesion pressure inputs (§4.3/D3): event refs + scope refs. Both
/// lists are existence-gated at write time (events table; live scope
/// instances — the edges `scope_ref` gate precedent).
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct CohesionPressure {
    /// `event.*` refs (existence-gated vs the events table).
    #[serde(default)]
    pub events: Vec<EntityId>,
    /// `scope.*` refs (existence-gated vs live scope instances).
    #[serde(default)]
    pub scopes: Vec<EntityId>,
}

/// The cohesion input blob (§4.3/D3): stored inputs ONLY — the cohesion
/// level COMPUTATION is simulation-side (§7; T4 stores inputs + level).
/// Leadership input = [`OrgStructure::leadership`] refs — deliberately
/// NOT duplicated here (single source of truth). Rule-system scores
/// (§3.2/§4.1) are read from character stat state at compute time.
///
/// Gate tiering per field (D3):
/// * `stock` — `item.catalog.*` refs EXISTENCE-GATED vs the
///   `item_catalog` table (since T5); `qty` integer ≥ 0 gated at T4.
/// * `conflicts` — `rel.edge.*` refs, EXISTENCE-GATED vs the edges
///   table. NO kind check (discord/hostility filtering is consumer-side;
///   kind is data). Membership-conformance ("among member chars") is
///   deliberately NOT a storage gate: membership can change after the
///   fact, and retro-invalidating stored inputs would be wrong.
/// * `pressure` — event refs existence-gated vs the events table
///   (id-addressable, `event_id` PK); scope refs existence-gated vs
///   live scope instances.
/// * `rep` — `rep.*` refs EXISTENCE-GATED vs the `rep` table since
///   the T4 flip of the grammar-only seam (§4.3's "T4 owns the
///   reputation system" IS task 0008, which landed the table); rep
///   refs resolve in the dangling report (live silent / retired →
///   Retired / missing → Missing).
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct CohesionInputs {
    /// Stocked goods (see struct docs; existence-gated vs the item
    /// catalog since T5).
    #[serde(default)]
    pub stock: Vec<StockItem>,
    /// Conflicting-edge refs (`rel.edge.*`; existence-gated).
    #[serde(default)]
    pub conflicts: Vec<EntityId>,
    /// Pressure event/scope refs (existence-gated).
    #[serde(default)]
    pub pressure: CohesionPressure,
    /// Reputation seam refs (`rep.*`; existence-gated vs the `rep`
    /// table since the T4 flip — grammar-first, liveness-last).
    #[serde(default)]
    pub rep: Vec<EntityId>,
}

/// The org structure blob (§4.3): leadership + filled offices, all
/// `char.*` refs (write-gated to LIVE character rows). Leadership ⊆
/// membership is NOT gated (leadership may precede membership
/// formalization — record, D2 step 7).
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct OrgStructure {
    /// Leadership refs (`char.*`; ordered data, order preserved).
    #[serde(default)]
    pub leadership: Vec<EntityId>,
    /// Office slots: slot name → held-by char ref (`char.*`). `BTreeMap`
    /// keeps the stored/serialized order deterministic.
    #[serde(default)]
    pub offices: BTreeMap<String, EntityId>,
}

// --- record type ---------------------------------------------------------------

/// One organization record (§4.3): the read shape of an `orgs` row.
///
/// # Two layers (mirrors characters, task 0007-T2)
///
/// Baseline rows ([`Provenance::Baseline`]) are packaged org archetypes —
/// immutable content; campaign rows ([`Provenance::Campaign`]) are the
/// single canonical mutable record. `archetype_ref` references a baseline
/// row by stable id (references, not duplication — §1.1).
///
/// # Membership ordering (§4.3)
///
/// [`membership`](Self::membership) is an ORDERED list of `char.*` ids:
/// array order IS membership order ("explicit ORDERED reference list,
/// never positional" — identity by ID, order is data). Duplicates are
/// allowed (record: membership is a list, not a set).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Org {
    /// The org's `org.*` id (§1.2 validated newtype; PK).
    pub id: EntityId,
    /// Grammar-only open kind (`faction`/`guild` per baseline, §4.3): a
    /// §1.2 word segment, equal to the id's kind segment.
    pub kind: String,
    /// Human-readable org name (declared data, free text; non-empty).
    pub label: String,
    /// Free-text purpose statement (empty allowed; DDL default `''`).
    pub purpose: String,
    /// Baseline archetype vs campaign record (§4.3 two layers).
    pub provenance: Provenance,
    /// The baseline archetype this campaign record references by stable
    /// id (§4.3 references-not-duplication); NULL for campaign-native
    /// orgs and baseline rows themselves.
    pub archetype_ref: Option<EntityId>,
    /// Anchoring scope instance (`scope.*`, §3.3; write-gated to live
    /// instances); NULL when unset.
    pub scope_ref: Option<EntityId>,
    /// The org's OWN record-level visibility tag (§1.6/§4.3): reads
    /// filter by audience ([`Visibility::visible_to_audience`]).
    pub visibility: Visibility,
    /// Structure blob: leadership + offices (§4.3; typed struct).
    pub structure: OrgStructure,
    /// ORDERED membership list (§4.3; order is data, duplicates allowed).
    pub membership: Vec<EntityId>,
    /// Cohesion inputs blob (§4.3/D3; stored inputs only — computation
    /// is simulation-side §7).
    pub cohesion_inputs: CohesionInputs,
    /// Current cohesion level: free data value (`cohesive`/`strained`/
    /// `fractured` are examples/data, NOT a hard-coded enum — §4.3; the
    /// simulation writes level changes as chronicle events, §7).
    pub cohesion_level: String,
}
