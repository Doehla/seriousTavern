//! The arcs DAL (§5.1, task 0008-T1): DDL, CRUD surface, visibility-
//! filtered reads, retirement, and the two-pass load-time dangling
//! report. Free functions over `&ReadOnlyStore` (tombstone.rs style) — this
//! module owns ALL arc SQL; the store layer only calls [`ensure_tables`]
//! for lifecycle convergence.
//!
//! Status is FROZEN at creation (0008-D2): [`update_arc`] has no status
//! parameter — status changes are §9 chronicle events, never in-place
//! field edits. Retirement is a hard delete + tombstone (characters
//! precedent). W-deferral (0008-D1): no transition-legality table, no
//! mutator pipeline — the enum IS the vocabulary.

use crate::shared::ids::EntityId;
use crate::shared::visibility::Visibility;
use crate::store::ReadOnlyStore;
use doltlite::{Row, Value};

use super::error::ArcError;
use super::types::{Arc, ArcStatus, LinkedEventRef};

/// Column list shared by every SELECT (row indices are positional —
/// must match the DDL column order).
const SELECT_COLUMNS: &str =
    "arc_id, status, stakes, participants, linked_events, scope_anchor, chapter_ref, visibility";

// --- row helpers (strict; corrupt rows refuse loudly) -------------------------

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, characters row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, ArcError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            ArcError::Store(crate::store::StoreError::Sql(format!(
                "arc row missing `{column}` cell"
            )))
        })
}

/// Optional text-or-null cell (nullable refs; present-but-not-text is a
/// corrupt row — characters `opt_text` precedent).
fn opt_text(row: &Row, idx: usize, column: &str) -> Result<Option<String>, ArcError> {
    match row.get(idx) {
        Some(Value::Text(s)) => Ok(Some(s.clone())),
        Some(Value::Null) | None => Ok(None),
        _ => Err(ArcError::Store(crate::store::StoreError::Sql(format!(
            "arc row column `{column}` is neither text nor null"
        )))),
    }
}

/// Parse a stored id cell; unparseable = corrupt data (structural
/// refusal — the cell carries no stake/participant context, so it
/// refuses as a store-level data bug, characters row-helper style).
fn parse_id_cell(raw: &str, column: &str) -> Result<EntityId, ArcError> {
    EntityId::parse(raw).map_err(|_| {
        ArcError::Store(crate::store::StoreError::Sql(format!(
            "arc row column `{column}` is not a valid id: `{raw}`"
        )))
    })
}

/// Parse a stored status cell (named [`ArcError::InvalidStatus`]).
fn parse_status(raw: &str) -> Result<ArcStatus, ArcError> {
    ArcStatus::parse(raw).ok_or_else(|| ArcError::InvalidStatus {
        raw: raw.to_string(),
    })
}

/// Parse a stored visibility cell (named [`ArcError::BadVisibility`]).
fn parse_visibility(raw: &str) -> Result<Visibility, ArcError> {
    Visibility::parse(raw).ok_or_else(|| ArcError::BadVisibility {
        raw: raw.to_string(),
    })
}

/// Parse a stored `stakes` cell: the ORDERED JSON array of id strings
/// (§5.1 — array order IS list order; dups allowed). Non-JSON, non-
/// array, or a non-id element = corrupt row
/// ([`ArcError::BadStakeRef`]).
fn parse_stakes(raw: &str) -> Result<Vec<EntityId>, ArcError> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| ArcError::BadStakeRef {
            raw: raw.to_string(),
        })?;
    let arr = value.as_array().ok_or_else(|| ArcError::BadStakeRef {
        raw: raw.to_string(),
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let s = entry.as_str().ok_or_else(|| ArcError::BadStakeRef {
            raw: entry.to_string(),
        })?;
        let parsed =
            EntityId::parse(s).map_err(|_| ArcError::BadStakeRef { raw: s.to_string() })?;
        // Read-side domain enforcement: a stored stake outside
        // scope/org/char/pred violates the §5.1 cell contract — refuse
        // loudly (grammar is store-free, so reads gate it too).
        if !matches!(parsed.domain(), "scope" | "org" | "char" | "pred") {
            return Err(ArcError::BadStakeRef { raw: s.to_string() });
        }
        out.push(parsed);
    }
    Ok(out)
}

/// Parse a stored `participants` cell (same ordered-array contract as
/// [`parse_stakes`]; corrupt rows refuse as
/// [`ArcError::BadParticipantRef`]).
fn parse_participants(raw: &str) -> Result<Vec<EntityId>, ArcError> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| ArcError::BadParticipantRef {
            raw: raw.to_string(),
        })?;
    let arr = value
        .as_array()
        .ok_or_else(|| ArcError::BadParticipantRef {
            raw: raw.to_string(),
        })?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let s = entry.as_str().ok_or_else(|| ArcError::BadParticipantRef {
            raw: entry.to_string(),
        })?;
        let parsed =
            EntityId::parse(s).map_err(|_| ArcError::BadParticipantRef { raw: s.to_string() })?;
        // Read-side domain enforcement (§5.1: participants are char/org
        // only) — a stored out-of-domain participant is a corrupt cell.
        if parsed.domain() != "char" && parsed.domain() != "org" {
            return Err(ArcError::BadParticipantRef { raw: s.to_string() });
        }
        out.push(parsed);
    }
    Ok(out)
}

/// Parse a stored `linked_events` cell: the ORDERED JSON array of
/// discriminated objects ([`LinkedEventRef::from_json`]); corrupt
/// cells refuse as [`ArcError::BadLinkedEvent`].
fn parse_linked_events(raw: &str) -> Result<Vec<LinkedEventRef>, ArcError> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| ArcError::BadLinkedEvent {
            raw: raw.to_string(),
        })?;
    let arr = value.as_array().ok_or_else(|| ArcError::BadLinkedEvent {
        raw: raw.to_string(),
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        out.push(
            LinkedEventRef::from_json(entry).map_err(|_| ArcError::BadLinkedEvent {
                raw: entry.to_string(),
            })?,
        );
    }
    Ok(out)
}
// --- row parsing (strict; corrupt rows refuse loudly) ----------------------------

/// Parse an `arcs` row (column order fixed by [`SELECT_COLUMNS`]).
fn parse_arc_row(row: Row) -> Result<Arc, ArcError> {
    let scope_anchor = opt_text(&row, 5, "scope_anchor")?;
    let chapter_ref = opt_text(&row, 6, "chapter_ref")?;
    Ok(Arc {
        id: parse_id_cell(&text(&row, 0, "arc_id")?, "arc_id")?,
        status: parse_status(&text(&row, 1, "status")?)?,
        stakes: parse_stakes(&text(&row, 2, "stakes")?)?,
        participants: parse_participants(&text(&row, 3, "participants")?)?,
        linked_events: parse_linked_events(&text(&row, 4, "linked_events")?)?,
        scope_anchor: match scope_anchor {
            Some(raw) => {
                let parsed = EntityId::parse(&raw)
                    .map_err(|_| ArcError::BadScopeAnchor { raw: raw.clone() })?;
                // Read-side domain enforcement (§5.1: scope_anchor is
                // scope.* only) — out-of-domain is a corrupt cell.
                if parsed.domain() != "scope" {
                    return Err(ArcError::BadScopeAnchor { raw });
                }
                Some(parsed)
            }
            None => None,
        },
        chapter_ref: match chapter_ref {
            Some(raw) => {
                let parsed = EntityId::parse(&raw)
                    .map_err(|_| ArcError::BadChapterRef { raw: raw.clone() })?;
                // Read-side domain enforcement (chapter_ref is chapter.*;
                // grammar-only seam — no existence gate, 0008-D6).
                if parsed.domain() != "chapter" {
                    return Err(ArcError::BadChapterRef { raw });
                }
                Some(parsed)
            }
            None => None,
        },
        visibility: parse_visibility(&text(&row, 7, "visibility")?)?,
    })
}

/// Fetch one RAW arc row; absent id = `Ok(None)` (not an error).
fn fetch_raw(store: &ReadOnlyStore, id: &EntityId) -> Result<Option<Arc>, ArcError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM arcs WHERE arc_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    Ok(Some(parse_arc_row(row)?))
}

// --- read surface ----------------------------------------------------------------

/// Fetch one arc by id (§5.1). `audience` `None` = GM view (no
/// filtering); `Some(audience)` hides `gm`-tagged arcs
/// ([`Visibility::visible_to_audience`]; orgs `get_org` precedent —
/// the layer FILTERS, never deletes). Absent id = `Ok(None)`.
pub fn get_arc(
    store: &ReadOnlyStore,
    id: &EntityId,
    audience: Option<Visibility>,
) -> Result<Option<Arc>, ArcError> {
    let Some(record) = fetch_raw(store, id)? else {
        return Ok(None);
    };
    if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
        return Ok(None);
    }
    Ok(Some(record))
}

/// List arcs ordered by arc_id (deterministic, §5.1), audience-
/// filtered like [`get_arc`] (orgs `list_orgs` precedent). NO content
/// filters at T1 (minimal surface).
pub fn list_arcs(
    store: &ReadOnlyStore,
    audience: Option<Visibility>,
) -> Result<Vec<Arc>, ArcError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM arcs ORDER BY arc_id"),
        &[],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let record = parse_arc_row(row)?;
        if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
            continue;
        }
        out.push(record);
    }
    Ok(out)
}
