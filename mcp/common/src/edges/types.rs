//! Edge record types (§4.2): [`EdgeRecord`], [`EvolutionEntry`],
//! [`TraversalRow`], and the [`EdgeFilter`] query struct — the read
//! shapes over the plain-SQL `edges` + `edge_evolution` tables (task
//! 0007-T3). Derived views (traversal paths) are recursive-CTE queries
//! over these tables, never stored (§4.2/§6.3 SqliteGraph decision).

use crate::shared::ids::EntityId;
use crate::shared::visibility::Visibility;

// --- record type ---------------------------------------------------------------

/// One typed relationship edge (§4.2): the read shape of an `edges`
/// row. Edges connect two endpoint ids (`char.*` or `org.*` — org
/// existence resolution lands with T4); relation semantics are
/// registered data (the `kind` grammar is open, never hard-coded).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct EdgeRecord {
    /// The edge's `rel.edge.*` id (§1.2 validated newtype; PK).
    pub id: EntityId,
    /// Human-readable label (declared data, free text).
    pub label: String,
    /// One endpoint (`char.*` | `org.*`); for directed edges this is
    /// the `from` side (vassal->liege semantics — data is never
    /// reinterpreted, §4.2).
    pub from_id: EntityId,
    /// The other endpoint (`char.*` | `org.*`); the `to` side of a
    /// directed edge.
    pub to_id: EntityId,
    /// One-way semantics recorded (`directed` = 1 in storage) vs
    /// symmetric (both ends equal). Load-bearing only for
    /// direction-respecting traversal; never reinterpreted.
    pub directed: bool,
    /// Relation type — registered data, extensible by registration,
    /// never hard-coded (§4.2): a §1.2 word segment, NOT an enum.
    pub kind: String,
    /// Graded intensity (numeric/level), scale is content-side;
    /// NULL when ungraded. No range gate (§4.2 has no normative
    /// scale).
    pub strength: Option<i64>,
    /// The edge's OWN visibility tag (§1.6/§4.2): `gm` or `player`.
    /// Read filtering: GM view (audience `None`) sees all; a player
    /// audience hides `gm`-tagged edges ([`Visibility::
    /// visible_to_audience`]).
    pub visibility: Visibility,
    /// Scope anchor (§3.3): a `scope.*` instance id, NULL when unset.
    /// Write-gated to a live scope instance (T2 `update_state`
    /// location precedent).
    pub scope_ref: Option<EntityId>,
    /// Belief seam pointer (§5; belief system lands in 0008): a
    /// `belief.*` id, grammar-validated only — no existence gate
    /// until belief storage exists. NULL when unset. EXCLUDED from
    /// the T3 dangling report (no belief storage to resolve against).
    pub belief_ref: Option<EntityId>,
    /// Per-witness KNOWLEDGE (§4.2): `char.*`/`org.*` ids of witnesses
    /// who know the relation — orthogonal to visibility, never filtered
    /// by audience. Char witness EXISTENCE is dangling-report territory
    /// only (secondary knowledge refs — not write-gated).
    pub believed_by: Vec<EntityId>,
}

// --- evolution (append-only dated history, §4.2) --------------------------------

/// One append-only dated change to an edge (§4.2 "ties drift and
/// decay... history of a relationship is queryable"): exactly one
/// row per changed field per [`crate::edges::update_edge`] call,
/// ordered by `seq` per edge.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct EvolutionEntry {
    /// The edge this change belongs to (`rel.edge.*`).
    pub edge_id: EntityId,
    /// Per-edge append order (MAX(seq)+1 at insert; PK part).
    pub seq: i64,
    /// Calendar day count the change landed on (§3.4 date type at the
    /// DAL layer; i64 in storage).
    pub day: i64,
    /// Kind changed to this value (NULL when this row records a
    /// strength change).
    pub kind: Option<String>,
    /// Strength changed to this value (NULL when this row records a
    /// kind change).
    pub strength: Option<i64>,
    /// Optional free-form context (NULL unless a caller supplies it —
    /// the Phase 5+ pipeline uses it).
    pub note: Option<String>,
}

// --- traversal (recursive-CTE result, §4.2/§6.3) ---------------------------------

/// One edge reached by [`crate::edges::traverse_from`] — edges-only
/// rows (root + endpoint nodes derivable by the consumer); ordered by
/// `(depth, edge_id)` for determinism. Retired edges are absent (rows
/// deleted + tombstoned) — traversal never resurrects them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TraversalRow {
    /// Hop distance from the root: 1 = first edge out of the root (the
    /// depth-0 seed row is the root node itself, not an edge, and is
    /// excluded from traversal output).
    pub depth: i64,
    /// The traversed edge's `rel.edge.*` id.
    pub edge_id: EntityId,
    /// The edge's `from_id` endpoint (as stored — direction-agnostic).
    pub from_id: EntityId,
    /// The edge's `to_id` endpoint (as stored).
    pub to_id: EntityId,
    /// Relation type of the traversed edge.
    pub kind: String,
    /// Graded intensity of the traversed edge; NULL when ungraded.
    pub strength: Option<i64>,
}

// --- query filter ------------------------------------------------------------------

/// Structured filter for [`crate::edges::list_edges`]: each `None`
/// field is unconstrained; conjunctive (all set fields must match).
/// `audience` visibility is NOT part of the filter — it is a separate
/// read-surface parameter (GM view `None` vs player audience).
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct EdgeFilter {
    /// Keep only edges with this relation kind.
    pub kind: Option<String>,
    /// Keep only edges anchored at this `scope.*` instance.
    pub scope_ref: Option<EntityId>,
    /// Keep only edges touching this endpoint id (`char.*` | `org.*`)
    /// as `from_id` OR `to_id`.
    pub endpoint: Option<EntityId>,
}
