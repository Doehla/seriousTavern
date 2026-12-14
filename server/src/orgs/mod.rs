//! Organization records (§4.3): factions, guilds, and other groups over
//! a single `orgs` table — the two-layer baseline/campaign model (the
//! characters analogy), ORDERED membership (order is data), the typed
//! `structure` blob (leadership + offices), the `cohesion_inputs`/
//! `cohesion_level` storage seam, and the two-pass dangling-ID policy
//! (§1.2) applied to org references.
//!
//! # Layout decision (mirrors characters/, edges/ 2026-12-12/13)
//!
//! State access lives IN this module: `orgs/` owns ALL org DDL + SQL +
//! ref resolution (its own DAL over [`Store`], tombstone.rs style). The
//! table lives in the same DoltLite store as everything else; the store
//! only knows the module for lifecycle wiring
//! ([`crate::store::db`] calls [`ensure_tables`] on create/open).
//!
//! # Model (§4.3 / task 0007-T4 decisions D1-D5)
//!
//! * **One table, two layers** (D1) distinguished by the `provenance`
//!   column — the characters two-layer analogy:
//!   * `baseline` rows are packaged org archetypes: immutable content,
//!     materialized into stories at creation (T8). Every update path
//!     refuses them ([`OrgError::ImmutableBaseline`]); baseline orgs ARE
//!     retirable (T2 D4 precedent).
//!   * `campaign` rows are the single canonical mutable record.
//! * **Membership is an ORDERED list** of `char.*` ids (§4.3/D2):
//!   array order IS membership order ("explicit ordered reference
//!   list, never positional"); duplicates allowed — membership is a
//!   list, not a set. Leadership ⊆ membership is NOT gated (leadership
//!   may precede membership formalization).
//! * **Cohesion inputs are stored, not computed** (§4.3/D3; computation
//!   is simulation-side §7): `stock` refs existence-gated vs the item
//!   catalog since T5 (qty gated at T4), `conflicts` existence-gated vs
//!   edges (NO kind check — kind is data), `pressure` events/scopes
//!   existence-gated, `rep` existence-gated vs the `rep` table since
//!   the T4 flip.
//!   `cohesion_level` is free text, required non-empty.
//! * **Edges may reference orgs as endpoints** (D2): the `edges`
//!   create path write-gates `org.*` endpoints to LIVE org rows; org
//!   refs join the edges dangling-report union (endpoints; witnesses
//!   stay char-only). Org's OWN dangling report resolves refs against
//!   chars ∪ edges ∪ events ∪ scope instances ∪ item-catalog entries
//!   (T5 flip) ∪ rep records (T4 flip — rep refs resolve, no longer
//!   excluded).

mod dal;
mod error;
mod types;

pub use dal::{
    create_org, dangling_report, ensure_tables, get_org, list_orgs, retire_org, update_org,
};
pub use error::OrgError;
pub use types::{CohesionInputs, CohesionPressure, Org, OrgStructure, Provenance, StockItem};
