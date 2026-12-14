//! The orgs DAL (§4.3): DDL, two-layer CRUD surface, membership
//! ordering, cohesion inputs/level storage, and the two-pass
//! load-time dangling report. Free functions over `&Store`
//! (tombstone.rs style) — this module owns ALL org SQL; the store
//! layer only calls [`ensure_tables`] for lifecycle convergence.

use crate::ids::{self, EntityId, IdIndex};
use crate::store::Store;
use crate::tombstone;
use crate::visibility::Visibility;
use doltlite::{Row, Value};

use super::error::OrgError;
use super::types::{CohesionInputs, Org, OrgStructure, Provenance};

// --- DDL (additive only; existing tables untouched) --------------------------

/// The `orgs` table statement (task 0007-T4). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by [`ensure_tables`]
/// (characters/edges precedent). One statement per entry — the public
/// query channel prepares a single statement per call. `structure` /
/// `membership` / `cohesion_inputs` are JSON TEXT columns with safe
/// defaults; `label`/`cohesion_level` are NOT NULL with runtime
/// non-emptiness guards ([`OrgError::EmptyLabel`] /
/// [`OrgError::EmptyCohesionLevel`]) — T2 NIT-1 lesson.
pub(super) const ORG_TABLE_DDL: [&str; 1] = ["CREATE TABLE IF NOT EXISTS orgs (
        org_id TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        label TEXT NOT NULL,
        purpose TEXT NOT NULL DEFAULT '',
        provenance TEXT NOT NULL,
        archetype_ref TEXT,
        scope_ref TEXT,
        visibility TEXT NOT NULL,
        structure TEXT NOT NULL DEFAULT '{}',
        membership TEXT NOT NULL DEFAULT '[]',
        cohesion_inputs TEXT NOT NULL DEFAULT '{}',
        cohesion_level TEXT NOT NULL
    )"];

/// Column list shared by every SELECT (row indices are positional).
const SELECT_COLUMNS: &str = "org_id, kind, label, purpose, provenance, \
     archetype_ref, scope_ref, visibility, structure, membership, \
     cohesion_inputs, cohesion_level";

// --- row helpers (strict; corrupt rows refuse loudly) -------------------------

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, characters row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, OrgError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            OrgError::Store(crate::store::StoreError::Sql(format!(
                "org row missing `{column}` cell"
            )))
        })
}

/// Optional text-or-null cell (nullable ref columns; present-but-not-text
/// is a corrupt row — characters `opt_text` precedent).
fn opt_text(row: &Row, idx: usize, column: &str) -> Result<Option<String>, OrgError> {
    match row.get(idx) {
        Some(Value::Text(s)) => Ok(Some(s.clone())),
        Some(Value::Null) | None => Ok(None),
        _ => Err(OrgError::Store(crate::store::StoreError::Sql(format!(
            "org row column `{column}` is neither text nor null"
        )))),
    }
}

/// Parse a stored id cell; unparseable = corrupt data (named
/// [`OrgError::MalformedId`] carrying the raw string).
fn parse_id(raw: &str) -> Result<EntityId, OrgError> {
    EntityId::parse(raw).map_err(|_| OrgError::MalformedId {
        raw: raw.to_string(),
    })
}

/// Parse a stored provenance cell (corrupt value = named store failure;
/// orgs has no dedicated `BadProvenance` variant — the characters
/// variant list is not copied wholesale).
fn parse_provenance(raw: &str) -> Result<Provenance, OrgError> {
    Provenance::parse(raw).ok_or_else(|| {
        OrgError::Store(crate::store::StoreError::Sql(format!(
            "org row has corrupt provenance `{raw}`"
        )))
    })
}

/// Parse a stored `structure` cell into the typed §4.3 blob
/// (corrupt/wrong-shape = [`OrgError::BadStructure`]).
fn parse_structure(raw: &str) -> Result<OrgStructure, OrgError> {
    serde_json::from_str(raw).map_err(|_| OrgError::BadStructure {
        raw: raw.to_string(),
    })
}

/// Parse a stored `membership` cell: the ORDERED JSON array of `char.*`
/// ids (§4.3 — array order IS membership order; corrupt/wrong-shape =
/// [`OrgError::BadMembership`]).
fn parse_membership(raw: &str) -> Result<Vec<EntityId>, OrgError> {
    serde_json::from_str(raw).map_err(|_| OrgError::BadMembership {
        raw: raw.to_string(),
    })
}

/// Parse a stored `cohesion_inputs` cell into the typed §4.3/D3 blob
/// (corrupt/wrong-shape = [`OrgError::BadCohesionInputs`]).
fn parse_cohesion_inputs(raw: &str) -> Result<CohesionInputs, OrgError> {
    serde_json::from_str(raw).map_err(|_| OrgError::BadCohesionInputs {
        raw: raw.to_string(),
    })
}

/// Serialize a §4.3 blob to JSON TEXT for storage. These are plain
/// data structs — serialization cannot fail today; the error arm
/// refuses loudly on any future shape regression (strict-row-helper
/// philosophy).
fn to_json<T: serde::Serialize + ?Sized>(value: &T) -> Result<String, OrgError> {
    serde_json::to_string(value).map_err(|e| {
        OrgError::Store(crate::store::StoreError::Sql(format!(
            "org JSON serialization failed: {e}"
        )))
    })
}

// --- lifecycle ------------------------------------------------------------------

/// Idempotent convergence step: ensure the `orgs` table exists so
/// stores created before task 0007-T4 converge on open without a
/// migration framework. Additive DDL only — existing tables untouched.
pub fn ensure_tables(store: &Store) -> Result<(), OrgError> {
    for statement in ORG_TABLE_DDL {
        store.query(statement, &[])?;
    }
    Ok(())
}

// --- existence + live-id helpers ------------------------------------------------

/// Org existence (create-time duplicate guard).
fn org_exists(store: &Store, id: &EntityId) -> Result<bool, OrgError> {
    let rows = store.query(
        "SELECT org_id FROM orgs WHERE org_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Resolve the provenance of an org row, if present (archetype-gate
/// input; `None` = no row).
fn org_provenance(store: &Store, id: &EntityId) -> Result<Option<Provenance>, OrgError> {
    let rows = store.query(
        "SELECT provenance FROM orgs WHERE org_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(parse_provenance(&text(row, 0, "provenance")?)?))
}

/// Whether a `char.*` ref resolves to a LIVE character row (membership
/// and structure gates; per-module private helper — the characters /
/// edges `character_live` pattern, no shared helper).
fn char_live(store: &Store, id: &EntityId) -> Result<bool, OrgError> {
    let rows = store.query(
        "SELECT id FROM characters WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether a `rel.edge.*` ref resolves to a LIVE edge row (cohesion
/// conflict gate; D3 — existence-gated, NO kind check: discord/hostility
/// filtering is consumer-side, kind is data).
fn edge_live(store: &Store, id: &EntityId) -> Result<bool, OrgError> {
    let rows = store.query(
        "SELECT id FROM edges WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether an `event.*` ref resolves to a LIVE event row (cohesion
/// pressure gate; D3 — events are id-addressable, `event_id` PK).
fn event_live(store: &Store, id: &EntityId) -> Result<bool, OrgError> {
    let rows = store.query(
        "SELECT event_id FROM events WHERE event_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether an `item.catalog.*` ref resolves to a LIVE `item_catalog`
/// row (cohesion stock gate; task 0007-T5 seam flip — stock is
/// catalog-only, owned rows never satisfy a stock ref). Private
/// per-module copy of the items-module existence check (characters/
/// edges/orgs precedent: modules own their ref resolution).
fn catalog_live(store: &Store, id: &EntityId) -> Result<bool, OrgError> {
    let rows = store.query(
        "SELECT catalog_id FROM item_catalog WHERE catalog_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether a `rep.*` cohesion-seam ref resolves to a LIVE `rep` row
/// (T4 flip of the grammar-only seam — mirrors [`catalog_live`] and
/// the T5 gate ordering; private per-module copy of the
/// reputation-module existence check, the same modules-own-their-ref-
/// resolution rule catalog_live documents).
fn rep_live(store: &Store, id: &EntityId) -> Result<bool, OrgError> {
    let rows = store.query(
        "SELECT rep_id FROM rep WHERE rep_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Pass-1 id set for the two-pass report (§1.2; characters
/// `live_ref_ids` precedent — duplicated per-module rather than shared,
/// the T3 review verdict): character ids ∪ edge ids ∪ event ids ∪
/// scope-instance ids ∪ item-catalog ids ∪ rep ids (task 0007-T5 seam
/// flip — stock refs resolve against the catalog; owned ids are
/// EXCLUDED, stock is catalog-only; T4 flip — cohesion rep refs resolve
/// against the `rep` table). UNION RATIONALE (D2): org refs point at
/// chars (membership/structure), edges (cohesion conflicts), events
/// (pressure), scope instances (scope_ref + pressure scopes), item
/// catalog entries (cohesion stock), and rep records (cohesion rep
/// seam); over-inclusion is safe because ids are domain-qualified
/// (§1.2) — an extra domain in the union can never shadow a ref it
/// does not own. Duplicate ids are impossible (PKs) — `index_ids`
/// would name one as a data bug.
fn live_ref_ids(store: &Store) -> Result<IdIndex, OrgError> {
    let mut ids: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT id FROM characters ORDER BY id", &[])? {
        ids.push(parse_id(&text(&row, 0, "id")?)?);
    }
    for row in store.query("SELECT id FROM edges ORDER BY id", &[])? {
        ids.push(parse_id(&text(&row, 0, "id")?)?);
    }
    for row in store.query("SELECT event_id FROM events ORDER BY event_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "event_id")?)?);
    }
    for row in store.query(
        "SELECT instance_id FROM scope_instances ORDER BY instance_id",
        &[],
    )? {
        ids.push(parse_id(&text(&row, 0, "instance_id")?)?);
    }
    for row in store.query(
        "SELECT catalog_id FROM item_catalog ORDER BY catalog_id",
        &[],
    )? {
        ids.push(parse_id(&text(&row, 0, "catalog_id")?)?);
    }
    for row in store.query("SELECT rep_id FROM rep ORDER BY rep_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "rep_id")?)?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

// --- write-time validation gates (§4.3/D2-D3 normative contracts) ---------------

/// Gate the org's own `scope_ref` (§3.3 anchoring; edges
/// `scope_ref`-gate precedent): `scope.*` grammar, then a LIVE scope
/// instance. [`OrgError::BadScopeRef`] / [`OrgError::UnknownScopeRef`].
fn gate_scope_ref(store: &Store, id: &EntityId, scope_ref: &EntityId) -> Result<(), OrgError> {
    if scope_ref.domain() != "scope" {
        return Err(OrgError::BadScopeRef {
            raw: scope_ref.as_str().to_string(),
        });
    }
    if store.get_scope_instance(scope_ref.as_str())?.is_none() {
        return Err(OrgError::UnknownScopeRef {
            id: id.as_str().to_string(),
            scope_ref: scope_ref.as_str().to_string(),
        });
    }
    Ok(())
}

/// Gate membership (§4.3/D2 step 7): every ref must resolve to a LIVE
/// character row. One named error per class — a non-`char.*` ref can
/// never resolve either, so it refuses as
/// [`OrgError::UnknownCharMember`] too. Order is data (the ORDERED
/// membership list): duplicates are allowed, membership is a list not a
/// set. Leadership ⊆ membership is NOT gated (leadership may precede
/// membership formalization — D2 record).
fn validate_membership(
    store: &Store,
    id: &EntityId,
    membership: &[EntityId],
) -> Result<(), OrgError> {
    for member in membership {
        if !char_live(store, member)? {
            return Err(OrgError::UnknownCharMember {
                id: id.as_str().to_string(),
                member: member.as_str().to_string(),
            });
        }
    }
    Ok(())
}

/// Gate the structure blob (§4.3/D2 step 7): leadership AND office
/// holder refs must each resolve to a LIVE character row (same named
/// error as membership). Office slot names are free data (no gate at
/// T4).
fn validate_structure(
    store: &Store,
    id: &EntityId,
    structure: &OrgStructure,
) -> Result<(), OrgError> {
    for leader in &structure.leadership {
        if !char_live(store, leader)? {
            return Err(OrgError::UnknownCharMember {
                id: id.as_str().to_string(),
                member: leader.as_str().to_string(),
            });
        }
    }
    for holder in structure.offices.values() {
        if !char_live(store, holder)? {
            return Err(OrgError::UnknownCharMember {
                id: id.as_str().to_string(),
                member: holder.as_str().to_string(),
            });
        }
    }
    Ok(())
}

/// Gate the cohesion inputs blob (§4.3/D3):
/// * `stock` — `item.catalog.*` refs EXISTENCE-GATED vs the
///   `item_catalog` table (task 0007-T5 seam flip; catalog-only —
///   owned rows never satisfy a stock ref) and `qty` integer ≥ 0
///   (integer-ness is type-enforced by `i64`). Gate order inside the
///   loop is grammar → qty → live-row: the grammar and qty gates keep
///   firing first, so the T4 negative-qty/grammar refusals are
///   unchanged (minimal blast radius).
/// * `conflicts` — EXISTENCE-GATED vs the edges table; NO kind check
///   (discord/hostility filtering is consumer-side; kind is data).
///   Membership-conformance ("among member chars") is deliberately NOT
///   a storage gate: membership can change after the fact, and
///   retro-invalidating stored inputs would be wrong.
/// * `pressure.events` — EXISTENCE-GATED vs the events table
///   (id-addressable, `event_id` PK); `pressure.scopes` — `scope.*`
///   grammar + live scope instance (same gate class as org `scope_ref`).
/// * `rep` — `rep.*` refs EXISTENCE-GATED vs the `rep` table (the T4
///   flip of the grammar-only seam — §4.3's "T4 owns the reputation
///   system" IS task 0008, which landed the table). Gate order inside
///   the loop is grammar → live-row (the T5 stock ordering: grammar
///   fires first, so the `BadRepRef` refusals are unchanged); rep refs
///   resolve in the dangling report (live silent / retired → Retired /
///   missing → Missing).
fn validate_cohesion_inputs(
    store: &Store,
    id: &EntityId,
    inputs: &CohesionInputs,
) -> Result<(), OrgError> {
    for item in &inputs.stock {
        if item.item_ref.domain() != "item" || item.item_ref.kind() != "catalog" {
            return Err(OrgError::BadStockRef {
                raw: item.item_ref.as_str().to_string(),
            });
        }
        if item.qty < 0 {
            return Err(OrgError::BadStockQty {
                raw: item.qty.to_string(),
            });
        }
        // Existence gate LAST (T5 flip): grammar/qty refusals above
        // fire first — the T4 test suite's neg-qty case (a well-formed
        // ref + negative qty) must keep its named error unchanged.
        if !catalog_live(store, &item.item_ref)? {
            return Err(OrgError::UnknownStockRef {
                id: id.as_str().to_string(),
                stock_ref: item.item_ref.as_str().to_string(),
            });
        }
    }
    for conflict in &inputs.conflicts {
        if !edge_live(store, conflict)? {
            return Err(OrgError::UnknownConflictEdge {
                id: id.as_str().to_string(),
                conflict: conflict.as_str().to_string(),
            });
        }
    }
    for event in &inputs.pressure.events {
        if !event_live(store, event)? {
            return Err(OrgError::UnknownPressureEvent {
                id: id.as_str().to_string(),
                event: event.as_str().to_string(),
            });
        }
    }
    for scope in &inputs.pressure.scopes {
        if scope.domain() != "scope" {
            return Err(OrgError::BadScopeRef {
                raw: scope.as_str().to_string(),
            });
        }
        if store.get_scope_instance(scope.as_str())?.is_none() {
            return Err(OrgError::UnknownPressureScope {
                id: id.as_str().to_string(),
                scope_ref: scope.as_str().to_string(),
            });
        }
    }
    for rep in &inputs.rep {
        if rep.domain() != "rep" {
            return Err(OrgError::BadRepRef {
                raw: rep.as_str().to_string(),
            });
        }
        // Existence gate LAST (T4 flip — T5 stock ordering): the
        // grammar refusal above fires first, so BadRepRef keeps its
        // named error.
        if !rep_live(store, rep)? {
            return Err(OrgError::UnknownRepRef {
                id: id.as_str().to_string(),
                rep_ref: rep.as_str().to_string(),
            });
        }
    }
    Ok(())
}

// --- create surface --------------------------------------------------------------

/// Create one organization record (§4.3; ids assigned by the caller —
/// this module validates, never generates). Validation order
/// (deterministic; D2 create chain): label non-empty (named
/// [`OrgError::EmptyLabel`] FIRST — T2 NIT-1 lesson) → id domain
/// (`org.*`) → kind grammar + id-kind agreement (the kind IS the id's
/// kind segment; characters `check_entry_id` precedent) → duplicate
/// guard → `archetype_ref` baseline gate (must resolve to a LIVE org
/// row with provenance `baseline`; unknown ref AND non-baseline row are
/// ONE named error, [`OrgError::UnknownArchetype`]; `None` =
/// campaign-native org, allowed) → `scope_ref` gate → membership +
/// structure char-ref gates → `visibility` parse → cohesion-input
/// gates → `cohesion_level` non-empty → INSERT. Baseline rows are
/// immutable content from here on (guard on every update path).
#[allow(clippy::too_many_arguments)]
pub fn create_org(
    store: &Store,
    id: &EntityId,
    kind: &str,
    provenance: Provenance,
    archetype_ref: Option<&EntityId>,
    label: &str,
    purpose: &str,
    scope_ref: Option<&EntityId>,
    visibility: &str,
    structure: &OrgStructure,
    membership: &[EntityId],
    cohesion_inputs: &CohesionInputs,
    cohesion_level: &str,
) -> Result<(), OrgError> {
    // Empty-label guard FIRST (§4.3: every org carries a human-readable
    // name; presence is type/DDL-enforced, non-emptiness is
    // runtime-enforced with a named refusal).
    if label.is_empty() {
        return Err(OrgError::EmptyLabel {
            id: id.as_str().to_string(),
        });
    }
    if id.domain() != "org" {
        return Err(OrgError::BadDomain {
            raw: id.as_str().to_string(),
        });
    }
    if !crate::ids::is_word_segment(kind) || kind != id.kind() {
        return Err(OrgError::BadKind {
            raw: kind.to_string(),
        });
    }
    if org_exists(store, id)? {
        return Err(OrgError::DuplicateOrg {
            id: id.as_str().to_string(),
        });
    }
    if let Some(ref_id) = archetype_ref {
        // Archetype gate (§4.3 two layers): must resolve to a LIVE row
        // whose provenance is `baseline`. Unknown id AND non-baseline
        // row both refuse as the SINGLE named variant (D1 — differs
        // from characters' two variants by design).
        match org_provenance(store, ref_id)? {
            Some(Provenance::Baseline) => {}
            _ => {
                return Err(OrgError::UnknownArchetype {
                    id: id.as_str().to_string(),
                    archetype_ref: ref_id.as_str().to_string(),
                });
            }
        }
    }
    if let Some(scope) = scope_ref {
        gate_scope_ref(store, id, scope)?;
    }
    validate_membership(store, id, membership)?;
    validate_structure(store, id, structure)?;
    let Some(vis) = Visibility::parse(visibility) else {
        return Err(OrgError::BadVisibility {
            raw: visibility.to_string(),
        });
    };
    validate_cohesion_inputs(store, id, cohesion_inputs)?;
    if cohesion_level.is_empty() {
        return Err(OrgError::EmptyCohesionLevel {
            id: id.as_str().to_string(),
        });
    }
    store.query(
        "INSERT INTO orgs \
         (org_id, kind, label, purpose, provenance, archetype_ref, scope_ref, \
          visibility, structure, membership, cohesion_inputs, cohesion_level) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(id.as_str().to_string()),
            Value::Text(kind.to_string()),
            Value::Text(label.to_string()),
            Value::Text(purpose.to_string()),
            Value::Text(provenance.as_str().to_string()),
            archetype_ref
                .map(|r| Value::Text(r.as_str().to_string()))
                .unwrap_or(Value::Null),
            scope_ref
                .map(|r| Value::Text(r.as_str().to_string()))
                .unwrap_or(Value::Null),
            Value::Text(vis.as_text().to_string()),
            Value::Text(to_json(structure)?),
            Value::Text(to_json(membership)?),
            Value::Text(to_json(cohesion_inputs)?),
            Value::Text(cohesion_level.to_string()),
        ],
    )?;
    Ok(())
}

// --- row parsing (strict; corrupt rows refuse loudly) ----------------------------

/// Parse an `orgs` row (column order fixed by [`SELECT_COLUMNS`]).
fn parse_org_row(row: Row) -> Result<Org, OrgError> {
    let vis_raw = text(&row, 7, "visibility")?;
    let visibility = Visibility::parse(&vis_raw).ok_or_else(|| OrgError::BadVisibility {
        raw: vis_raw.clone(),
    })?;
    Ok(Org {
        id: parse_id(&text(&row, 0, "org_id")?)?,
        kind: text(&row, 1, "kind")?,
        label: text(&row, 2, "label")?,
        purpose: text(&row, 3, "purpose")?,
        provenance: parse_provenance(&text(&row, 4, "provenance")?)?,
        archetype_ref: match opt_text(&row, 5, "archetype_ref")? {
            Some(raw) => Some(parse_id(&raw)?),
            None => None,
        },
        scope_ref: match opt_text(&row, 6, "scope_ref")? {
            Some(raw) => Some(parse_id(&raw)?),
            None => None,
        },
        visibility,
        structure: parse_structure(&text(&row, 8, "structure")?)?,
        membership: parse_membership(&text(&row, 9, "membership")?)?,
        cohesion_inputs: parse_cohesion_inputs(&text(&row, 10, "cohesion_inputs")?)?,
        cohesion_level: text(&row, 11, "cohesion_level")?,
    })
}

/// Fetch one raw row by id (`None` = absent).
fn fetch_raw(store: &Store, id: &EntityId) -> Result<Option<Org>, OrgError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM orgs WHERE org_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_org_row).transpose()
}

// --- read surface ----------------------------------------------------------------

/// Fetch one org by id (§4.3). `audience` `None` = GM view (no
/// filtering); `Some(audience)` hides `gm`-tagged orgs
/// ([`Visibility::visible_to_audience`]; the edges `get_edge`
/// precedent — §1.6 "nothing secret by omission": the layer FILTERS,
/// never deletes). Absent id = `Ok(None)` (not an error).
pub fn get_org(
    store: &Store,
    id: &EntityId,
    audience: Option<Visibility>,
) -> Result<Option<Org>, OrgError> {
    let Some(record) = fetch_raw(store, id)? else {
        return Ok(None);
    };
    if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
        return Ok(None);
    }
    Ok(Some(record))
}

/// List org records ordered by id (deterministic, §4.3),
/// audience-filtered like [`get_org`]. NO filters at T4 (minimal
/// surface; T10 `org_query` extends — D4).
pub fn list_orgs(store: &Store, audience: Option<Visibility>) -> Result<Vec<Org>, OrgError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM orgs ORDER BY org_id"),
        &[],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let record = parse_org_row(row)?;
        if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
            continue;
        }
        out.push(record);
    }
    Ok(out)
}

// --- update surface (campaign rows only; D4 immutability guard) -------------------

/// Fetch the RAW row and apply the D4 immutability guard: baseline rows
/// refuse every update path with [`OrgError::ImmutableBaseline`]
/// (characters `fetch_mutable` precedent); absent rows refuse with
/// [`OrgError::UnknownOrg`].
fn fetch_mutable(store: &Store, id: &EntityId) -> Result<Org, OrgError> {
    let record = fetch_raw(store, id)?.ok_or_else(|| OrgError::UnknownOrg {
        id: id.as_str().to_string(),
    })?;
    if record.provenance == Provenance::Baseline {
        return Err(OrgError::ImmutableBaseline {
            id: id.as_str().to_string(),
        });
    }
    Ok(record)
}

/// Update mutable state fields (§4.3) — campaign rows only (D4). Patch
/// semantics: each parameter `None` leaves that column UNCHANGED;
/// `Some` replaces it wholesale (membership order is replaced as a
/// unit — D5.2). Changed-field gates re-run BEFORE the UPDATE (T2
/// precedent): `scope_ref` live-instance gate, `visibility` parse,
/// membership/structure char-ref gates, cohesion-input gates,
/// `cohesion_level` non-empty. All-`None` = named [`OrgError::NoChange`]
/// (edges `update_edge` precedent — a named refusal, not a silent
/// no-op). `label`/`kind`/`provenance`/`archetype_ref` are IMMUTABLE
/// after create (characters precedent — no parameter for them here).
/// `scope_ref` cannot be CLEARED at T4 (COALESCE patch: `None` =
/// unchanged, never "set to NULL").
#[allow(clippy::too_many_arguments)]
pub fn update_org(
    store: &Store,
    id: &EntityId,
    purpose: Option<&str>,
    scope_ref: Option<&EntityId>,
    visibility: Option<&str>,
    structure: Option<&OrgStructure>,
    membership: Option<&[EntityId]>,
    cohesion_inputs: Option<&CohesionInputs>,
    cohesion_level: Option<&str>,
) -> Result<(), OrgError> {
    if purpose.is_none()
        && scope_ref.is_none()
        && visibility.is_none()
        && structure.is_none()
        && membership.is_none()
        && cohesion_inputs.is_none()
        && cohesion_level.is_none()
    {
        return Err(OrgError::NoChange {
            id: id.as_str().to_string(),
        });
    }
    fetch_mutable(store, id)?;
    if let Some(scope) = scope_ref {
        gate_scope_ref(store, id, scope)?;
    }
    if let Some(vis) = visibility.filter(|v| Visibility::parse(v).is_none()) {
        return Err(OrgError::BadVisibility {
            raw: vis.to_string(),
        });
    }
    if let Some(structure) = structure {
        validate_structure(store, id, structure)?;
    }
    if let Some(membership) = membership {
        validate_membership(store, id, membership)?;
    }
    if let Some(inputs) = cohesion_inputs {
        validate_cohesion_inputs(store, id, inputs)?;
    }
    if cohesion_level.is_some_and(|l| l.is_empty()) {
        return Err(OrgError::EmptyCohesionLevel {
            id: id.as_str().to_string(),
        });
    }
    // One COALESCE UPDATE (single-statement query channel): a NULL
    // parameter keeps the stored column — `None` means "unchanged" at
    // this layer, never "set to NULL". JSON blobs serialize up front
    // (errors propagate; a NULL parameter means "unchanged").
    let purpose_val = purpose.map(|p| Value::Text(p.to_string()));
    let scope_val = scope_ref.map(|r| Value::Text(r.as_str().to_string()));
    let visibility_val = visibility.map(|v| Value::Text(v.to_string()));
    let structure_val = match structure {
        Some(s) => Some(Value::Text(to_json(s)?)),
        None => None,
    };
    let membership_val = match membership {
        Some(m) => Some(Value::Text(to_json(m)?)),
        None => None,
    };
    let cohesion_inputs_val = match cohesion_inputs {
        Some(c) => Some(Value::Text(to_json(c)?)),
        None => None,
    };
    let cohesion_level_val = cohesion_level.map(|l| Value::Text(l.to_string()));
    store.query(
        "UPDATE orgs SET purpose = COALESCE(?, purpose), \
         scope_ref = COALESCE(?, scope_ref), \
         visibility = COALESCE(?, visibility), \
         structure = COALESCE(?, structure), \
         membership = COALESCE(?, membership), \
         cohesion_inputs = COALESCE(?, cohesion_inputs), \
         cohesion_level = COALESCE(?, cohesion_level) \
         WHERE org_id = ?",
        &[
            purpose_val.unwrap_or(Value::Null),
            scope_val.unwrap_or(Value::Null),
            visibility_val.unwrap_or(Value::Null),
            structure_val.unwrap_or(Value::Null),
            membership_val.unwrap_or(Value::Null),
            cohesion_inputs_val.unwrap_or(Value::Null),
            cohesion_level_val.unwrap_or(Value::Null),
            Value::Text(id.as_str().to_string()),
        ],
    )?;
    Ok(())
}

// --- retirement (§1.8/§4.3) --------------------------------------------------------

/// Retire an org: DELETE the row + [`tombstone::add`] so later refs
/// classify Retired, never Missing (§1.8/§1.2 pattern — the
/// `retire_character`/`retire_edge` precedent; baseline orgs ARE
/// retirable — T2 D4 precedent). Unknown id refuses with
/// [`OrgError::UnknownOrg`] and mints NO tombstone — otherwise a ref
/// to a never-existent id would misclassify Retired instead of Missing.
pub fn retire_org(store: &Store, id: &EntityId, reason: &str) -> Result<(), OrgError> {
    if !org_exists(store, id)? {
        return Err(OrgError::UnknownOrg {
            id: id.as_str().to_string(),
        });
    }
    store.query(
        "DELETE FROM orgs WHERE org_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    tombstone::add(store, id, reason).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => OrgError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => OrgError::Id(e),
    })?;
    Ok(())
}

// --- two-pass load-time dangling report (§1.2/§1.8) ---------------------------------

/// Pass-1 live set + pass-2 report (characters/edges
/// `dangling_report` precedents): for every org row, refs =
/// `scope_ref` anchor + membership char refs + structure leadership and
/// office char refs + cohesion conflict edge refs + cohesion pressure
/// event and scope refs + cohesion stock item refs (task 0007-T5 seam
/// flip) + cohesion rep seam refs (T4 flip); resolved against the
/// union live id set (chars ∪ edges ∪ events ∪ scope instances ∪
/// item-catalog entries ∪ rep records — [`live_ref_ids`] rationale)
/// and the tombstone index — retired ≠ missing
/// ([`crate::ids::find_dangling`]).
pub fn dangling_report(store: &Store) -> Result<crate::ids::DanglingReport, OrgError> {
    let live = live_ref_ids(store)?;
    let mut refs: Vec<EntityId> = Vec::new();
    for row in store.query(
        "SELECT scope_ref, membership, structure, cohesion_inputs FROM orgs ORDER BY org_id",
        &[],
    )? {
        if let Some(raw) = opt_text(&row, 0, "scope_ref")? {
            refs.push(parse_id(&raw)?);
        }
        refs.extend(parse_membership(&text(&row, 1, "membership")?)?);
        let structure = parse_structure(&text(&row, 2, "structure")?)?;
        for leader in &structure.leadership {
            refs.push(leader.clone());
        }
        for holder in structure.offices.values() {
            refs.push(holder.clone());
        }
        let inputs = parse_cohesion_inputs(&text(&row, 3, "cohesion_inputs")?)?;
        refs.extend(inputs.conflicts.iter().cloned());
        refs.extend(inputs.pressure.events.iter().cloned());
        refs.extend(inputs.pressure.scopes.iter().cloned());
        // Stock refs enter the report since T5 (write-gated to live
        // catalog rows at create/update; a retired catalog entry shows
        // up here as Retired, never Missing).
        refs.extend(inputs.stock.iter().map(|stock| stock.item_ref.clone()));
        // Rep refs enter the report since the T4 flip (write-gated to
        // live rep rows at create/update; a retired rep shows up here
        // as Retired, never Missing).
        refs.extend(inputs.rep.iter().cloned());
    }
    let tombstoned = tombstone::index(store).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => OrgError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => OrgError::Id(e),
    })?;
    Ok(ids::find_dangling(refs.iter(), &live, &tombstoned))
}
