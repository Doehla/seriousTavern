//! Protected-list representation (§5 of the T1 design brief; task doc
//! T1: DERIVED from existing data — no new tables/columns).
//!
//! The three user-confirmed protected categories (game_system.md §7):
//!
//! 1. [`ProtectedCategory::PlayerAgreedEvent`] — ids of events with
//!    `player_agreed = 1`. Agreed iff player_agreed (event.rs status
//!    derivation); `player_agreed` and `undecided` are mutually
//!    exclusive, and the `world_event` flag is orthogonal (confers
//!    nothing here). No flag-filtered DAL exists, so the resolver uses
//!    the raw [`crate::store::Store::query`] read channel.
//! 2. [`ProtectedCategory::PcOwnedState`] — inventory
//!    (`item_owned.owner_id`), known facts (`beliefs.holder`),
//!    relationships (`rep.holder`) AND pc-incident edges
//!    (`edges.from_id`/`edges.to_id`), all keyed on the PC id. The PC
//!    identity is pass-injected (no stored PC marker exists): callers
//!    thread it through; the pc is domain-gated `char.*`/`org.*` (the
//!    beliefs holder-gate precedent).
//! 3. [`ProtectedCategory::CanonAnchor`] — baseline-provenance content
//!    ids across characters / item_catalog / orgs / rule_modules /
//!    rule_entries (the immutable-materialized-content tier; the
//!    fetch_mutable guards refuse Baseline updates).
//!
//! NOT protected (explicit boundaries):
//!
//! * `player_agreed = 0` events — undecided/proposed, "open for
//!   negotiation"; the `world_event` flag confers nothing.
//! * Campaign-provenance content (the mutable record).
//! * Items/beliefs/rep owned/held by non-pc; edges not incident to the
//!   pc.
//! * Threads: no owner column (only giver + participants JSON), and
//!   the §7.1 list is "inventory, relationships, known facts" ⇒ T1
//!   protects no thread.
//! * Visibility is not protection: resolvers ignore visibility tags
//!   (protection is the GM-side sim invariant, the safety valves).

use std::collections::BTreeSet;

use crate::ids::EntityId;
use crate::simulation::SimulationError;
use crate::store::Store;
use crate::store::StoreError;
use doltlite::Value;

/// The three user-confirmed protected categories (game_system.md §7).
/// Pure taxonomy for callers (T9 gates per category); the resolvers
/// below are the enforcement surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectedCategory {
    /// Events the player explicitly agreed to (§3.5 flags).
    PlayerAgreedEvent,
    /// State owned/held/incident to the player character.
    PcOwnedState,
    /// Baseline-provenance content (immutable materialized content).
    CanonAnchor,
}

/// Category 2 result: the PC's owned/held/incident ids, partitioned by
/// the owning column (empty sets are legal — an untouched PC).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcOwnedProtected {
    /// `item_owned` rows with `owner_id = pc` (inventory).
    pub owned_items: BTreeSet<EntityId>,
    /// `beliefs` rows with `holder = pc` (known facts).
    pub held_beliefs: BTreeSet<EntityId>,
    /// `rep` rows with `holder = pc` (relationships).
    pub held_reputation: BTreeSet<EntityId>,
    /// `edges` rows incident to the pc (`from_id` or `to_id`).
    pub adjacent_edges: BTreeSet<EntityId>,
}

/// Category 3 result: baseline-provenance content ids per table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonAnchors {
    /// `characters` rows with `provenance = 'baseline'`.
    pub characters: BTreeSet<EntityId>,
    /// `item_catalog` rows with `provenance = 'baseline'`.
    pub catalog_items: BTreeSet<EntityId>,
    /// `orgs` rows with `provenance = 'baseline'`.
    pub orgs: BTreeSet<EntityId>,
    /// `rule_modules` rows with `provenance = 'baseline'`.
    pub rule_modules: BTreeSet<EntityId>,
    /// `rule_entries` rows with `provenance = 'baseline'`.
    pub rule_entries: BTreeSet<EntityId>,
}

// --- helpers (raw read channel; corrupt cells refuse loudly) ----------------

/// Run one id-column SELECT, collecting parsed ids into a set. Row
/// order comes from the query; the set dedupes. A missing/non-text id
/// cell or an unparseable id is a store-level data bug (reputation
/// `parse_id_cell` precedent) — refused as [`SimulationError::Store`]
/// naming the raw cell.
fn query_ids(
    store: &Store,
    sql: &str,
    params: &[Value],
) -> Result<BTreeSet<EntityId>, SimulationError> {
    let rows = store.query(sql, params).map_err(SimulationError::Store)?;
    let mut out = BTreeSet::new();
    for row in rows {
        let raw = row.get(0).and_then(|v| v.as_str()).ok_or_else(|| {
            SimulationError::Store(StoreError::Sql(
                "protected row is missing its id cell".to_string(),
            ))
        })?;
        let id = EntityId::parse(raw).map_err(|e| {
            SimulationError::Store(StoreError::Sql(format!(
                "protected id cell `{raw}` is not a valid id: {e}"
            )))
        })?;
        out.insert(id);
    }
    Ok(out)
}

// --- category 1: player-agreed events ---------------------------------------

/// Category 1: ids of events with `player_agreed = 1` (§3.5: agreed
/// iff player_agreed; undecided events are open for negotiation and
/// NOT protected). Raw query via the store's read channel — no
/// flag-filtered DAL exists.
pub fn protected_event_ids(store: &Store) -> Result<BTreeSet<EntityId>, SimulationError> {
    query_ids(
        store,
        "SELECT event_id FROM events WHERE player_agreed = 1 ORDER BY event_id",
        &[],
    )
}

// --- category 2: PC-owned state ----------------------------------------------

/// Category 2: PC-owned state for `pc` — inventory
/// (`item_owned.owner_id`), known facts (`beliefs.holder`),
/// relationships (`rep.holder`), and pc-incident edges
/// (`edges.from_id`/`edges.to_id`).
///
/// The pc is domain-gated `char.*`/`org.*` (beliefs holder-gate
/// precedent — org-level state is first-class); anything else is a
/// named [`SimulationError::BadPcDomain`]. Visibility tags are
/// ignored: protection is the GM-side sim invariant, not an audience
/// filter.
///
/// # Errors
///
/// [`SimulationError::BadPcDomain`] when `pc`'s domain is neither
/// `char` nor `org`; [`SimulationError::Store`] for store failures.
pub fn protected_pc_owned(
    store: &Store,
    pc: &EntityId,
) -> Result<PcOwnedProtected, SimulationError> {
    if !matches!(pc.domain(), "char" | "org") {
        return Err(SimulationError::BadPcDomain {
            raw: pc.as_str().to_string(),
        });
    }
    let pc_param = Value::Text(pc.as_str().to_string());
    Ok(PcOwnedProtected {
        owned_items: query_ids(
            store,
            "SELECT owned_id FROM item_owned WHERE owner_id = ? ORDER BY owned_id",
            std::slice::from_ref(&pc_param),
        )?,
        held_beliefs: query_ids(
            store,
            "SELECT belief_id FROM beliefs WHERE holder = ? ORDER BY belief_id",
            std::slice::from_ref(&pc_param),
        )?,
        held_reputation: query_ids(
            store,
            "SELECT rep_id FROM rep WHERE holder = ? ORDER BY rep_id",
            std::slice::from_ref(&pc_param),
        )?,
        adjacent_edges: query_ids(
            store,
            "SELECT id FROM edges WHERE from_id = ? OR to_id = ? ORDER BY id",
            &[pc_param.clone(), pc_param],
        )?,
    })
}

// --- category 3: canon anchors ------------------------------------------------

/// One baseline-provenance table scan: `SELECT <id_col> FROM <table>
/// WHERE provenance = 'baseline' ORDER BY <id_col>`. Table/column
/// names are internal constants (never user input), so interpolation
/// is injection-safe.
fn baseline_ids(
    store: &Store,
    table: &str,
    id_col: &str,
) -> Result<BTreeSet<EntityId>, SimulationError> {
    let sql =
        format!("SELECT {id_col} FROM {table} WHERE provenance = 'baseline' ORDER BY {id_col}");
    query_ids(store, &sql, &[])
}

/// Category 3: baseline-provenance content ids across characters,
/// item_catalog, orgs, rule_modules, and rule_entries — the immutable
/// materialized-content tier (campaign-provenance rows are the
/// mutable record and NOT protected).
pub fn protected_canon_anchors(store: &Store) -> Result<CanonAnchors, SimulationError> {
    Ok(CanonAnchors {
        characters: baseline_ids(store, "characters", "id")?,
        catalog_items: baseline_ids(store, "item_catalog", "catalog_id")?,
        orgs: baseline_ids(store, "orgs", "org_id")?,
        rule_modules: baseline_ids(store, "rule_modules", "module_id")?,
        rule_entries: baseline_ids(store, "rule_entries", "entry_id")?,
    })
}
