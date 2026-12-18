//! Item record types (§4.4): [`Provenance`] and [`CatalogItem`] /
//! [`OwnedItem`] — the read shape of a single `item_catalog` /
//! `item_owned` table row (task 0007-T5). Module-local `Provenance`
//! mirrors [`crate::characters`] — the FOURTH precedent after
//! `rules/types.rs`, `chronicle/provenance.rs`, and `orgs/types.rs`
//! (module-owned duplication IS the established pattern — do not
//! unify).

use crate::shared::ids::EntityId;

// --- enums (bare lowercase TEXT in storage; parse/as_str helpers) ------------

/// Content provenance (§4.4/§1.3): baseline catalog entry vs
/// campaign-created entry — the characters two-layer analogy. Mirrors
/// [`crate::orgs::Provenance`] (module-local by design: each subsystem
/// owns its marker vocabulary; the stored TEXT forms match).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Provenance {
    /// Shipped with the baseline: immutable, read-only content
    /// materialized into stories at creation (§1.3). Not a mutable
    /// record — content, like baseline rule modules/character archetypes.
    Baseline,
    /// Campaign-created: the canonical mutable catalog entry. The
    /// campaign may ADD catalog entries (§4.4 "same pattern as
    /// §4.1/§4.3"); baseline rows refuse updates, campaign rows do not.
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

// --- record types ---------------------------------------------------------------

/// One item catalog entry (§4.4 baseline layer): the read shape of an
/// `item_catalog` row. The catalog is the DEFINITION layer — what an
/// item IS; owned inventory ([`OwnedItem`]) references it by stable id.
///
/// # properties (§4.4 authored properties)
///
/// `properties` is the raw JSON value (coder decision: `serde_json::Value`
/// rather than a typed map — the characters body/stats JSON-blob
/// precedent; the shape is authored data, not engine schema). Stored as
/// JSON TEXT, parse-strict on read: a corrupt row refuses loudly with
/// [`crate::items::ItemError::BadProperties`], never silently defaults.
///
/// # resclass_ref (grammar-only seam)
///
/// `resclass_ref` is a `resclass.*` id (grammar-gated at write; no
/// existence gate — `resclass` is a registry-only domain with no record
/// table at T5, like `pred`; the existence gate lands with the resclass
/// tables). NULL when unset.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CatalogItem {
    /// The entry's `item.catalog.*` id (§1.2 validated newtype; PK).
    pub catalog_id: EntityId,
    /// Human-readable item name (declared data, free text; non-empty —
    /// `EmptyName` guard, T2 NIT-1 lesson).
    pub name: String,
    /// Free-text description (empty allowed; DDL default `''`).
    pub description: String,
    /// Free-text category (empty allowed; DDL default `''` — data, no
    /// enum, cohesion_level precedent).
    pub category: String,
    /// Optional `resclass.*` resource-class ref (grammar-only seam;
    /// NULL when unset).
    pub resclass_ref: Option<EntityId>,
    /// Authored properties blob (JSON value; parse-strict — see struct
    /// docs).
    pub properties: serde_json::Value,
    /// Baseline entry vs campaign-created (§4.4 two layers).
    pub provenance: Provenance,
}

/// One owned item record (§4.4 campaign layer): the read shape of an
/// `item_owned` row. Owned inventory is ALWAYS campaign-native — there
/// is no provenance column (the catalog table IS the baseline layer;
/// owned rows reference it by stable id).
///
/// # Mutability (§4.4 exact)
///
/// "Quantity and location are campaign-mutable fields" → update mutates
/// [`qty`](Self::qty) and [`scope_ref`](Self::scope_ref) ONLY.
/// [`catalog_ref`](Self::catalog_ref) and [`owner_id`](Self::owner_id)
/// are IMMUTABLE after create: transfer/acquisition are chronicle
/// events (§4.4 "Mutations are events"; W-class item_transfer, Phase
/// 5+), never direct row edits.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OwnedItem {
    /// The record's `item.owned.*` id (§1.2 validated newtype; PK).
    pub owned_id: EntityId,
    /// The referenced catalog entry (`item.catalog.*`; write-gated to a
    /// LIVE `item_catalog` row; immutable after create).
    pub catalog_ref: EntityId,
    /// Stack quantity (integer ≥ 0; 0 = valid empty stack; campaign-
    /// mutable).
    pub qty: i64,
    /// The owning character (`char.*`) or org (`org.*`) — write-gated
    /// to a LIVE character/org row; immutable after create.
    pub owner_id: EntityId,
    /// Location anchor (`scope.*`, §3.3; write-gated to a live scope
    /// instance; campaign-mutable); NULL when unset. Location is
    /// expressed SOLELY by this column (§3.3 "locations are scope
    /// instances"; the `loc` id domain stays registered-but-unused).
    pub scope_ref: Option<EntityId>,
}
