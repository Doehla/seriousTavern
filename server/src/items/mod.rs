//! Item catalog and owned inventory (§4.4): the item DEFINITION layer
//! (`item_catalog`) and the campaign-owned inventory layer
//! (`item_owned`) — the two-layer baseline/campaign model (the
//! characters analogy) split across two tables, with kind encoded in
//! the id prefix (`item.catalog.*` / `item.owned.*`), ref-validation
//! gates (catalog/resclass/owner/scope), and owner/scope queries for
//! the T10 `inventory_query` tool.
//!
//! # Layout decision (mirrors characters/, edges/, orgs/ 2026-12-12/13)
//!
//! State access lives IN this module: `items/` owns ALL item DDL + SQL +
//! ref resolution (its own DAL over [`Store`], tombstone.rs style). The
//! tables live in the same DoltLite store as everything else; the store
//! only knows the module for lifecycle wiring
//! ([`crate::store::db`] calls [`ensure_tables`] on create/open).
//!
//! # Model (§4.4 / task 0007-T5 decisions D1-D5)
//!
//! * **Two tables, two layers** (D1): `item_catalog` is the DEFINITION
//!   layer (what an item IS; may carry `baseline` provenance —
//!   immutable content that refuses updates via
//!   [`ItemError::ImmutableBaseline`]; campaign-native rows are
//!   mutable; baseline entries ARE retirable), and `item_owned` is the
//!   CAMPAIGN layer (always campaign-native; no provenance column —
//!   the catalog table IS the baseline layer). Owned rows reference
//!   catalog entries by stable id.
//! * **Mutability** (§4.4 exact): owned updates mutate `qty` and
//!   `scope_ref` (location) ONLY — `catalog_ref`/`owner_id` are
//!   IMMUTABLE after create; transfer/acquisition are chronicle events
//!   (§4.4 "Mutations are events"; W-class `item_transfer`, Phase 5+).
//! * **Ref gates** (D2a): `catalog_ref` gated to a LIVE `item_catalog`
//!   row; `owner_id` gated to a LIVE `char.*`/`org.*` row; `scope_ref`
//!   gated to a live scope instance; `resclass_ref` is a GRAMMAR-ONLY
//!   seam (`resclass.*` domain — registry-only domain with no record
//!   table at T5, like `pred`).
//! * **No visibility/audience columns** (§4.4 silent; §8.3
//!   `inventory_query` filters by owner/scope, not audience tags — keep
//!   minimal). No secondary indexes (list = ORDER BY id; T10 adds if
//!   needed — orgs precedent).
//! * **Seams this ticket flips** (D2b/D2c): event `resource_reqs` item
//!   refs and org `cohesion_inputs.stock` item refs become
//!   existence-checked (item ids enter both dangling-report unions via
//!   per-module private live sets; retired ≠ missing).

mod dal;
mod error;
mod types;

pub use dal::{
    create_catalog_item, create_owned_item, ensure_tables, get_catalog_item, get_owned,
    list_catalog_items, list_owned_by_owner, list_owned_by_scope, list_owned_items,
    retire_catalog_item, retire_owned_item, update_catalog_item, update_owned_item,
};
pub use error::ItemError;
pub use types::{CatalogItem, OwnedItem, Provenance};
