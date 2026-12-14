//! Typed relationship edges (§4.2): a plain-SQL graph layer — the
//! `edges` table (one row per `rel.edge.*` record) plus the
//! `edge_evolution` append-only dated change history — with the
//! recursive-CTE reachability traversal (§6.3 SqliteGraph decision) and
//! the two-pass dangling-ID policy (§1.2) applied to edge references.
//!
//! # Layout decision (mirrors characters/, 2026-12-12)
//!
//! State access lives IN this module: `edges/` owns ALL edge DDL + SQL +
//! ref resolution (its own DAL over [`Store`], tombstone.rs style). The
//! tables live in the same DoltLite store as everything else; the store
//! only knows the module for lifecycle wiring ([`crate::store::db`]
//! calls [`ensure_tables`] on create/open).
//!
//! # Model (§4.2 / task 0007-T3 decisions D1-D4)
//!
//! * **Plain-SQL tables, no second mechanism** (D1): derived views
//!   (traversal paths) are recursive-CTE queries over the tables, never
//!   stored. `edge_evolution` makes relationship history queryable —
//!   "ties drift and decay" (§4.2): every DAL-level kind/strength
//!   change lands as a dated row via [`update_edge`].
//! * **Relation semantics are registered data** (§4.2): `kind` is
//!   grammar-checked (word segments), never hard-coded as an enum —
//!   extensible by registration. `directed` records one-way semantics
//!   (vassal->liege); data is never reinterpreted, and it is
//!   load-bearing only for direction-respecting traversal (D4).
//! * **Endpoints are refs, not duplication** (§1.1/§4.2): `from_id`/
//!   `to_id` name `char.*`/`org.*` ids. Char endpoints gate at write
//!   (must resolve to a LIVE character — T2 `archetype_ref` precedent);
//!   org existence resolution lands with T4. `believed_by` is a
//!   per-witness KNOWLEDGE list (JSON array) — orthogonal to
//!   visibility, never filtered by audience; char witness existence is
//!   dangling-report territory only (secondary refs, not write-gated).
//! * **The edge carries its OWN visibility tag** (§1.6/§4.2): `gm` or
//!   `player`. Reads filter by audience ([`Visibility::
//!   visible_to_audience`]; `None` = GM view, no filtering) — nothing
//!   secret by omission, the layer FILTERS, never deletes.
//! * **Seams for later systems**: `scope_ref` anchors an edge to a live
//!   scope instance (§3.3, write-gated); `belief_ref` is the §5 belief
//!   seam — existence-gated at creation against the `beliefs` table
//!   (0008-T3 D4 flip; `UnknownBeliefRef`) and belief refs join the
//!   dangling report (retired ≠ missing via tombstone).
//! * **References are gated twice** (§1.2): create-time named refusals
//!   and a load-time [`dangling_report`] (two-pass: load all → resolve
//!   refs → report unresolved, retired ≠ missing via
//!   [`crate::tombstone`]). Retirement is DELETE + tombstone
//!   ([`retire_edge`]) — the brief's "retirement, not deletion" names
//!   the SEMANTICS.

mod dal;
mod error;
mod types;

pub use dal::{
    create_edge, dangling_report, ensure_tables, evolution_for_edge, get_edge, list_edges,
    retire_edge, traverse_from, update_edge,
};
pub use error::EdgeError;
pub use types::{EdgeFilter, EdgeRecord, EvolutionEntry, TraversalRow};
