//! The orgs DAL (§4.3): DDL, two-layer CRUD surface, membership
//! ordering, cohesion inputs/level storage, and the two-pass
//! load-time dangling report. Free functions over `&ReadOnlyStore`
//! (tombstone.rs style) — this module owns ALL org SQL; the store
//! layer only calls [`ensure_tables`] for lifecycle convergence.

use crate::shared::ids::EntityId;
use crate::shared::visibility::Visibility;
use crate::store::ReadOnlyStore;
use doltlite::{Row, Value};

use super::error::OrgError;
use super::types::{CohesionInputs, Org, OrgStructure, Provenance};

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
fn fetch_raw(store: &ReadOnlyStore, id: &EntityId) -> Result<Option<Org>, OrgError> {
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
    store: &ReadOnlyStore,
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
pub fn list_orgs(
    store: &ReadOnlyStore,
    audience: Option<Visibility>,
) -> Result<Vec<Org>, OrgError> {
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
