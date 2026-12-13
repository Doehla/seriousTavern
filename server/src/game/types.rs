//! Game pack wire types + typed content (task 0006-T8, §3 content source).
//! Wire types mirror the store's record types with `String` ids — the
//! baseline precedent (`BaselineEntity` validates ids on load); the typed
//! content carries parsed [`EntityId`]s/`Date`s/enums for T9 to
//! materialize into the story store.

use serde::Deserialize;
use serde_json::Value;

use crate::calendar::{CalendarStructure, Date};
use crate::ids::EntityId;
use crate::rules::RuleKind;
use crate::store::LoreTier;
use crate::visibility::Visibility;

// --- wire types (String ids; validated/converted on load) --------------------

/// One lore entry in `lore.json` (mirrors [`LoreRecord`](crate::store::LoreRecord)
/// minus store-only concerns).
#[derive(Deserialize)]
pub struct LoreWire {
    /// `lore.<kind>.<slug>` id.
    pub id: String,
    /// Lore kind (word segment; validated on load).
    pub kind: String,
    /// Tier string: `static` / `evolving` ([`LoreTier::parse`]).
    pub tier: String,
    /// Scope-instance anchor id.
    pub scope_anchor: String,
    /// Visibility string (§1.6; [`Visibility::parse`]).
    pub visibility: String,
    /// Free-form body payload (tolerant: unknown keys skipped, §1.8).
    pub body: Value,
    /// Human label.
    pub label: String,
}

/// One rule module in `rules.json` (mirrors
/// [`RuleModule`](crate::rules::RuleModule) minus provenance/created_at —
/// pack content materializes as `Provenance::Baseline` at T9).
#[derive(Deserialize)]
pub struct ModuleWire {
    /// `rule.<kind>.<slug>` module id.
    pub module_id: String,
    /// Human label.
    pub label: String,
    /// Free-form module body.
    pub body: Value,
}

/// One rule entry in `rules.json` (mirrors
/// [`RuleEntry`](crate::rules::RuleEntry) minus provenance/created_at).
#[derive(Deserialize)]
pub struct EntryWire {
    /// `rule.<kind>.<slug>` entry id.
    pub entry_id: String,
    /// The module this entry belongs to (must be declared in the pack).
    pub module_id: String,
    /// Entry kind string: `check` / `tracker` / `procedure`
    /// ([`RuleKind::parse`]).
    pub kind: String,
    /// Stable refs into other ids (never positional, §3.6).
    pub refs: Vec<String>,
    /// Free-form entry body.
    pub body: Value,
}

/// One event template in `events.json` (mirrors
/// [`EventRecord`](crate::store::EventRecord); dates are day numbers on
/// the wire, converted via [`Date::try_from_day_number`] on load).
#[derive(Deserialize)]
pub struct EventWire {
    /// `event.<kind>.<slug>` id.
    pub event_id: String,
    /// Scope-instance anchor id.
    pub scope_anchor: String,
    /// Target day number (non-negative).
    pub scheduled_day: i64,
    /// Optional window start day number.
    pub window_start: Option<i64>,
    /// Optional window end day number.
    pub window_end: Option<i64>,
    /// _Player-agreed_ flag (§3.5).
    pub player_agreed: bool,
    /// _Undecided_ flag (§3.5).
    pub undecided: bool,
    /// _World event_ flag (§3.5).
    pub world_event: bool,
    /// Visibility string (§1.6).
    pub visibility: String,
    /// Prerequisite ids (stable, never positional, §3.6).
    pub prereqs: Vec<String>,
    /// Resource requirements (§3.6).
    pub resource_reqs: Vec<ResourceReqWire>,
}

/// One resource requirement in `events.json` (mirrors
/// [`ResourceReq`](crate::store::ResourceReq)).
#[derive(Deserialize)]
pub struct ResourceReqWire {
    /// `item.*` / `resclass.*` ref.
    pub id: String,
    /// Optional quantity.
    pub qty: Option<u32>,
}

/// One scope kind in `scope.json` (mirrors
/// [`ScopeKindDecl`](crate::store::ScopeKindDecl)).
#[derive(Deserialize)]
pub struct KindWire {
    /// Kind name (word segment).
    pub kind: String,
    /// Parent kind name (word segment) or absent for a root kind.
    pub parent_kind: Option<String>,
    /// Human label.
    pub label: String,
}

/// One scope instance in `scope.json` (mirrors
/// [`ScopeInstance`](crate::store::ScopeInstance)).
#[derive(Deserialize)]
pub struct InstanceWire {
    /// `scope.<kind>.<slug>` instance id.
    pub id: String,
    /// The kind this instance belongs to (must be declared in the pack).
    pub kind: String,
    /// Parent instance id or absent for a root instance.
    pub parent: Option<String>,
    /// Human label.
    pub label: String,
}

/// One calendar declaration in `calendar.json` (T7 serde types reused
/// directly — the structure is data, §3.4).
#[derive(Deserialize)]
pub struct CalendarDeclWire {
    /// `cal.<kind>.<slug>` declaration id.
    pub cal_id: String,
    /// The declared structure (validated by [`CalendarStructure`] itself).
    pub structure: CalendarStructure,
}

/// One baseline character archetype in `characters.json` (mirrors
/// [`CharacterRecord`](crate::characters::CharacterRecord) minus
/// store-only concerns: provenance/archetype_ref are materialization
/// concerns, location/health/status_flags/stats are campaign state and
/// avatar/portrait/voice are per-story assignments — none are wire
/// fields, T7 brief D2).
#[derive(Deserialize)]
pub struct CharWire {
    /// `char.<kind>.<slug>` id.
    pub id: String,
    /// Human-readable label (declared data, free text).
    pub label: String,
    /// Kind string (`npc`/`pc` per baseline, §4.1): a word segment that
    /// must equal the id's kind segment (the characters store gate).
    pub kind: String,
    /// Free-form body payload (§4.1 field groups as tolerant JSON —
    /// §1.8 precedent: the loader never interprets body content).
    pub body: Value,
}

/// One baseline org archetype in `orgs.json` (mirrors
/// [`Org`](crate::orgs::Org) minus store-only concerns:
/// provenance/archetype_ref/visibility are materialization concerns;
/// cohesion_inputs' conflicts/pressure/rep lists are campaign-state
/// seams not present in baseline wires — T7 brief D2/D3).
#[derive(Deserialize)]
pub struct OrgWire {
    /// `org.<kind>.<slug>` id.
    pub id: String,
    /// Human-readable org name (declared data, free text).
    pub label: String,
    /// Grammar-only open kind (word segment; must equal the id's kind
    /// segment — the orgs store gate).
    pub kind: String,
    /// Free-form body payload (purpose/mandate/structure; tolerant).
    pub body: Value,
    /// ORDERED membership list of `char.*` refs (§4.3: array order IS
    /// membership order; duplicates allowed).
    pub members: Vec<String>,
    /// Cohesion level: free text (data, not an enum — §4.3).
    pub cohesion_level: String,
    /// Stocked goods (item catalog refs + quantities).
    pub stock: Vec<StockWire>,
    /// Anchoring scope instance ref (`scope.*`) or null when unset.
    pub scope_anchor: Option<String>,
}

/// One stock entry in `orgs.json` (mirrors
/// [`StockItem`](crate::orgs::StockItem) with a String id; the wire
/// key is `item_ref` per the T7 brief — the store's `StockItem`
/// serializes the same field as `ref`).
#[derive(Deserialize)]
pub struct StockWire {
    /// `item.catalog.*` ref.
    pub item_ref: String,
    /// Stock quantity (integer ≥ 0; negative qty is refused at load —
    /// mirrors the orgs store's `BadStockQty` gate, which re-gates at
    /// materialization).
    pub qty: i64,
}

/// One baseline item catalog entry in `items.json` (mirrors
/// [`CatalogItem`](crate::items::CatalogItem) minus provenance — a
/// materialization concern).
#[derive(Deserialize)]
pub struct ItemWire {
    /// `item.catalog.<slug>` id.
    pub catalog_id: String,
    /// Human-readable item name (non-empty — the items store guard).
    pub name: String,
    /// Free-text description (empty allowed).
    pub description: String,
    /// Free-text category (empty allowed).
    pub category: String,
    /// Optional `resclass.*` ref (grammar-only seam per T5 — no
    /// resclass registry/table; null when unset).
    pub resclass_ref: Option<String>,
    /// Authored properties blob (tolerant JSON).
    pub properties: Value,
}

// --- file wrappers (top-level keys per content file; D2) ---------------------

/// `game.json` manifest: slug + version + content-file inventory.
#[derive(Deserialize)]
pub struct ManifestFile {
    /// Game slug (word segment).
    pub slug: String,
    /// Pack version (monotonic per game; recorded, not interpreted here).
    pub version: u32,
    /// Content files present in the pack (relative names; `game.json`
    /// itself is not listed). The inventory is authoritative: unlisted
    /// files on disk are ignored.
    pub content: Vec<String>,
}

/// `calendar.json` wrapper.
#[derive(Deserialize)]
pub struct CalendarFile {
    /// Calendar declarations (may be empty).
    pub calendars: Vec<CalendarDeclWire>,
}

/// `lore.json` wrapper.
#[derive(Deserialize)]
pub struct LoreFile {
    /// Lore entries (may be empty).
    pub lore: Vec<LoreWire>,
}

/// `rules.json` wrapper.
#[derive(Deserialize)]
pub struct RulesFile {
    /// Rule modules (may be empty).
    pub modules: Vec<ModuleWire>,
    /// Rule entries (may be empty).
    pub entries: Vec<EntryWire>,
}

/// `events.json` wrapper.
#[derive(Deserialize)]
pub struct EventsFile {
    /// Event templates (may be empty).
    pub events: Vec<EventWire>,
}

/// `scope.json` wrapper.
#[derive(Deserialize)]
pub struct ScopeFile {
    /// Scope kind declarations (may be empty).
    pub kinds: Vec<KindWire>,
    /// Scope instances (may be empty).
    pub instances: Vec<InstanceWire>,
}

/// `characters.json` wrapper.
#[derive(Deserialize)]
pub struct CharactersFile {
    /// Baseline character archetypes (may be empty).
    pub characters: Vec<CharWire>,
}

/// `orgs.json` wrapper.
#[derive(Deserialize)]
pub struct OrgsFile {
    /// Baseline org archetypes (may be empty).
    pub orgs: Vec<OrgWire>,
}

/// `items.json` wrapper.
#[derive(Deserialize)]
pub struct ItemsFile {
    /// Baseline item catalog entries (may be empty).
    pub items: Vec<ItemWire>,
}
// --- typed content (validated; T9 materializes into the story store) ---------

/// One validated lore entry (ids parsed, tier/visibility parsed).
#[derive(Debug, Clone, PartialEq)]
pub struct LoreRec {
    /// Parsed `lore.*` id.
    pub id: EntityId,
    /// Lore kind (word segment, validated on load).
    pub kind: String,
    /// Parsed tier.
    pub tier: LoreTier,
    /// Parsed scope anchor.
    pub scope_anchor: EntityId,
    /// Parsed visibility (§1.6).
    pub visibility: Visibility,
    /// Body payload.
    pub body: Value,
    /// Human label.
    pub label: String,
}

/// One validated rule module.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleRec {
    /// Parsed `rule.*` module id.
    pub module_id: EntityId,
    /// Human label.
    pub label: String,
    /// Body payload.
    pub body: Value,
}

/// One validated rule entry.
#[derive(Debug, Clone, PartialEq)]
pub struct EntryRec {
    /// Parsed `rule.*` entry id.
    pub entry_id: EntityId,
    /// Parsed module id (declared in the pack or dangling-reported).
    pub module_id: EntityId,
    /// Parsed kind.
    pub kind: RuleKind,
    /// Parsed refs.
    pub refs: Vec<EntityId>,
    /// Body payload.
    pub body: Value,
}

/// One validated event template (dates converted to [`Date`]).
#[derive(Debug, Clone, PartialEq)]
pub struct EventRec {
    /// Parsed `event.*` id.
    pub event_id: EntityId,
    /// Parsed scope anchor.
    pub scope_anchor: EntityId,
    /// Target date.
    pub scheduled_date: Date,
    /// Optional window start.
    pub window_start: Option<Date>,
    /// Optional window end.
    pub window_end: Option<Date>,
    /// _Player-agreed_ flag (§3.5).
    pub player_agreed: bool,
    /// _Undecided_ flag (§3.5).
    pub undecided: bool,
    /// _World event_ flag (§3.5).
    pub world_event: bool,
    /// Visibility tag (§1.6).
    pub visibility: Visibility,
    /// Prerequisite ids.
    pub prereqs: Vec<EntityId>,
    /// Resource requirements.
    pub resource_reqs: Vec<ResourceReqRec>,
}

/// One validated resource requirement.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceReqRec {
    /// Parsed `item.*`/`resclass.*` ref.
    pub id: EntityId,
    /// Optional quantity.
    pub qty: Option<u32>,
}

/// One validated scope kind declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct KindRec {
    /// Kind name (word segment, validated on load).
    pub kind: String,
    /// Parent kind name or absent (root).
    pub parent_kind: Option<String>,
    /// Human label.
    pub label: String,
}

/// One validated scope instance.
#[derive(Debug, Clone, PartialEq)]
pub struct InstanceRec {
    /// Parsed `scope.*` id.
    pub id: EntityId,
    /// Kind name (must be declared in the pack).
    pub kind: String,
    /// Parent instance id or absent (root); unresolved parents land in
    /// the dangling report (load-time policy, §1.2).
    pub parent: Option<EntityId>,
    /// Human label.
    pub label: String,
}

/// One validated baseline character archetype (id parsed; kind
/// word-segment-validated and checked to agree with the id's kind
/// segment — the characters store gate, named here rather than at
/// materialization).
#[derive(Debug, Clone, PartialEq)]
pub struct CharRec {
    /// Parsed `char.*` id.
    pub id: EntityId,
    /// Human-readable label.
    pub label: String,
    /// Kind (word segment; equals the id's kind segment).
    pub kind: String,
    /// Body payload (tolerant — the loader never interprets it).
    pub body: Value,
}

/// One validated baseline org archetype (ids parsed; member/stock/
/// scope_anchor refs collected for the pack-wide dangling pass).
#[derive(Debug, Clone, PartialEq)]
pub struct OrgRec {
    /// Parsed `org.*` id.
    pub id: EntityId,
    /// Human-readable org name.
    pub label: String,
    /// Kind (word segment; equals the id's kind segment — the orgs
    /// store gate).
    pub kind: String,
    /// Body payload (purpose/mandate/structure; tolerant).
    pub body: Value,
    /// ORDERED membership list (array order preserved verbatim;
    /// duplicates allowed — §4.3 order is data).
    pub members: Vec<EntityId>,
    /// Cohesion level (free text).
    pub cohesion_level: String,
    /// Stocked goods (parsed item refs + quantities).
    pub stock: Vec<StockRec>,
    /// Anchoring scope ref or absent; unresolved anchors land in the
    /// dangling report (load-time policy, §1.2).
    pub scope_anchor: Option<EntityId>,
}

/// One validated org stock entry.
#[derive(Debug, Clone, PartialEq)]
pub struct StockRec {
    /// Parsed `item.catalog.*` ref.
    pub item_ref: EntityId,
    /// Stock quantity (integer ≥ 0; preserved verbatim).
    pub qty: i64,
}

/// One validated baseline item catalog entry (id parsed; `resclass_ref`
/// is a grammar-only seam — domain-checked, never in the dangling
/// report, T5 precedent).
#[derive(Debug, Clone, PartialEq)]
pub struct ItemRec {
    /// Parsed `item.catalog.*` id.
    pub catalog_id: EntityId,
    /// Human-readable item name (non-empty).
    pub name: String,
    /// Free-text description.
    pub description: String,
    /// Free-text category.
    pub category: String,
    /// Parsed `resclass.*` ref or absent (grammar-only seam).
    pub resclass_ref: Option<EntityId>,
    /// Authored properties blob.
    pub properties: Value,
}

/// A fully validated game content pack (D4): typed content ready for T9
/// to materialize. Store-free by construction — no `Store` anywhere in
/// this module (thin loader, user decision 2026-12-12).
#[derive(Debug, Clone, PartialEq)]
pub struct GamePack {
    /// Game slug from the manifest (word segment).
    pub slug: String,
    /// Pack version from the manifest.
    pub version: u32,
    /// Calendar declarations: `(cal.* id, structure)` pairs.
    pub calendars: Vec<(EntityId, CalendarStructure)>,
    /// Validated lore entries.
    pub lore: Vec<LoreRec>,
    /// Validated rule modules.
    pub modules: Vec<ModuleRec>,
    /// Validated rule entries.
    pub entries: Vec<EntryRec>,
    /// Validated event templates.
    pub events: Vec<EventRec>,
    /// Validated scope kind declarations.
    pub scope_kinds: Vec<KindRec>,
    /// Validated scope instances.
    pub scope_instances: Vec<InstanceRec>,
    /// Validated baseline character archetypes (§4.1).
    pub characters: Vec<CharRec>,
    /// Validated baseline org archetypes (§4.3).
    pub orgs: Vec<OrgRec>,
    /// Validated baseline item catalog entries (§4.4).
    pub items: Vec<ItemRec>,
}
