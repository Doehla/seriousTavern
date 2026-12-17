//! The arcs DAL (§5.1, task 0008-T1): DDL, CRUD surface, visibility-
//! filtered reads, retirement, and the two-pass load-time dangling
//! report. Free functions over `&Store` (tombstone.rs style) — this
//! module owns ALL arc SQL; the store layer only calls [`ensure_tables`]
//! for lifecycle convergence.
//!
//! Status is FROZEN at creation (0008-D2): [`update_arc`] has no status
//! parameter — status changes are §9 chronicle events, never in-place
//! field edits. Retirement is a hard delete + tombstone (characters
//! precedent). W-deferral (0008-D1): no transition-legality table, no
//! mutator pipeline — the enum IS the vocabulary.

use crate::ids::{self, EntityId, IdIndex};
use crate::store::Store;
use crate::tombstone;
use crate::visibility::Visibility;
use doltlite::{Row, Value};

use super::error::ArcError;
use super::types::{Arc, ArcStatus, LinkedEventRef};

// --- DDL (additive only; existing tables untouched) --------------------------

/// The `arcs` table statement (task 0008-T1, §5.1). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by [`ensure_tables`]
/// (characters/dal.rs precedent). One statement per entry — the public
/// query channel prepares a single statement per call. No kind
/// column (kind = id segment 2, 0008-D2); no timestamp/provenance/
/// tombstone columns (0008-D1/D7; retirement rides the shared
/// tombstone table).
pub(super) const ARC_TABLE_DDL: [&str; 1] = [
    "CREATE TABLE IF NOT EXISTS arcs (arc_id TEXT PRIMARY KEY, status TEXT NOT NULL, stakes TEXT NOT NULL DEFAULT '[]', participants TEXT NOT NULL DEFAULT '[]', linked_events TEXT NOT NULL DEFAULT '[]', scope_anchor TEXT, chapter_ref TEXT, visibility TEXT NOT NULL)",
];

/// Column list shared by every SELECT (row indices are positional —
/// must match the DDL column order).
const SELECT_COLUMNS: &str =
    "arc_id, status, stakes, participants, linked_events, scope_anchor, chapter_ref, visibility";

/// Ensure the `arcs` table exists (store lifecycle convergence).
pub fn ensure_tables(store: &Store) -> Result<(), ArcError> {
    for statement in ARC_TABLE_DDL {
        store.query(statement, &[])?;
    }
    Ok(())
}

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

// --- existence + liveness helpers ----------------------------------------------

/// Arc existence (create-time duplicate guard, characters
/// `character_exists` precedent).
fn arc_exists(store: &Store, id: &EntityId) -> Result<bool, ArcError> {
    let rows = store.query(
        "SELECT arc_id FROM arcs WHERE arc_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Live character-row check (orgs `char_live` precedent).
fn char_live(store: &Store, id: &EntityId) -> Result<bool, ArcError> {
    let rows = store.query(
        "SELECT id FROM characters WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Live org-row check.
fn org_live(store: &Store, id: &EntityId) -> Result<bool, ArcError> {
    let rows = store.query(
        "SELECT org_id FROM orgs WHERE org_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Live event-row check (planned beats resolve vs the `events` table).
fn event_live(store: &Store, id: &EntityId) -> Result<bool, ArcError> {
    let rows = store.query(
        "SELECT event_id FROM events WHERE event_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Chronicle record existence by `(pass_id, step_seq)` PK pair (the
/// derived id `{pass_id}#{step_seq}` is not an `EntityId`, so the pair
/// is queried directly — chronicle/record.rs record_id derivation).
fn chronicle_live(store: &Store, pass_id: &str, step_seq: i64) -> Result<bool, ArcError> {
    let rows = store.query(
        "SELECT id FROM chronicle WHERE pass_id = ? AND step_seq = ?",
        &[Value::Text(pass_id.to_string()), Value::Integer(step_seq)],
    )?;
    Ok(!rows.is_empty())
}

// --- validation gates (grammar first, liveness last) ----------------------------

/// Gate one stake (§5.1: `scope`/`org`/`char`/`pred`). Domain grammar
/// first ([`ArcError::BadStakeRef`]), then liveness: `scope.*` vs live
/// scope instances, `org.*` vs live orgs, `char.*` vs live characters.
/// `pred.*` is GRAMMAR-ONLY — no liveness table exists until T8/T9
/// (store/event.rs pred skip) — so it skips the liveness check (T5).
fn gate_stake(store: &Store, id: &EntityId, stake: &EntityId) -> Result<(), ArcError> {
    if !matches!(stake.domain(), "scope" | "org" | "char" | "pred") {
        return Err(ArcError::BadStakeRef {
            raw: stake.as_str().to_string(),
        });
    }
    if stake.domain() == "scope" && store.get_scope_instance(stake.as_str())?.is_none() {
        return Err(ArcError::UnknownStakeRef {
            id: id.as_str().to_string(),
            raw: stake.as_str().to_string(),
        });
    }
    if stake.domain() == "org" && !org_live(store, stake)? {
        return Err(ArcError::UnknownStakeRef {
            id: id.as_str().to_string(),
            raw: stake.as_str().to_string(),
        });
    }
    if stake.domain() == "char" && !char_live(store, stake)? {
        return Err(ArcError::UnknownStakeRef {
            id: id.as_str().to_string(),
            raw: stake.as_str().to_string(),
        });
    }
    Ok(())
}

/// Gate one participant (§5.1: `char`/`org` only — orgs
/// `validate_membership` precedent). Grammar first, liveness second;
/// a non-`char`/`org` ref can never resolve either, so it refuses as
/// [`ArcError::BadParticipantRef`] (grammar) before liveness is
/// considered.
fn gate_participant(store: &Store, id: &EntityId, participant: &EntityId) -> Result<(), ArcError> {
    if participant.domain() != "char" && participant.domain() != "org" {
        return Err(ArcError::BadParticipantRef {
            raw: participant.as_str().to_string(),
        });
    }
    let live = if participant.domain() == "char" {
        char_live(store, participant)?
    } else {
        org_live(store, participant)?
    };
    if !live {
        return Err(ArcError::UnknownParticipantRef {
            id: id.as_str().to_string(),
            raw: participant.as_str().to_string(),
        });
    }
    Ok(())
}

/// Gate one linked-event ref: `event.*` beats must be event-domain and
/// resolve against the `events` table; chronicle refs must resolve
/// against the `chronicle` PK pair. Shape is type-enforced at write
/// time (the typed enum IS the shape); a non-`event`-domain id inside
/// an [`LinkedEventRef::Event`] refuses as
/// [`ArcError::BadLinkedEvent`].
fn gate_linked_event(
    store: &Store,
    id: &EntityId,
    linked: &LinkedEventRef,
) -> Result<(), ArcError> {
    match linked {
        LinkedEventRef::Chronicle { pass_id, step_seq } => {
            if !chronicle_live(store, pass_id, *step_seq)? {
                return Err(ArcError::UnknownChronicleRef {
                    id: id.as_str().to_string(),
                    pass_id: pass_id.clone(),
                    step_seq: *step_seq,
                });
            }
            Ok(())
        }
        LinkedEventRef::Event(event_id) => {
            if event_id.domain() != "event" {
                return Err(ArcError::BadLinkedEvent {
                    raw: event_id.as_str().to_string(),
                });
            }
            if !event_live(store, event_id)? {
                return Err(ArcError::UnknownEventRef {
                    id: id.as_str().to_string(),
                    raw: event_id.as_str().to_string(),
                });
            }
            Ok(())
        }
    }
}

/// Gate `scope_anchor` (§5.1: nullable `scope.*`; edges grammar-gate
/// precedent): domain grammar first ([`ArcError::BadScopeAnchor`]),
/// then a LIVE scope instance ([`ArcError::UnknownScopeAnchor`]).
fn gate_scope_anchor(store: &Store, id: &EntityId, anchor: &EntityId) -> Result<(), ArcError> {
    if anchor.domain() != "scope" {
        return Err(ArcError::BadScopeAnchor {
            raw: anchor.as_str().to_string(),
        });
    }
    if store.get_scope_instance(anchor.as_str())?.is_none() {
        return Err(ArcError::UnknownScopeAnchor {
            id: id.as_str().to_string(),
            raw: anchor.as_str().to_string(),
        });
    }
    Ok(())
}

/// Gate `chapter_ref` (§5.1 L822-827): GRAMMAR-ONLY seam — domain
/// check ONLY, no existence gate, no Unknown variant (0008-D6: the
/// chapter system is a later phase; a dangling chapter ref is legal
/// and excluded from the dangling report).
fn gate_chapter_ref(chapter_ref: &EntityId) -> Result<(), ArcError> {
    if chapter_ref.domain() != "chapter" {
        return Err(ArcError::BadChapterRef {
            raw: chapter_ref.as_str().to_string(),
        });
    }
    Ok(())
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
fn fetch_raw(store: &Store, id: &EntityId) -> Result<Option<Arc>, ArcError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM arcs WHERE arc_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    Ok(Some(parse_arc_row(row)?))
}

// --- create -------------------------------------------------------------------------

/// Create an arc (§5.1). Validation order (characters create
/// precedent — grammar first, liveness last): `arc` domain gate ->
/// duplicate-id guard -> [`ArcError::EmptyStakes`] -> stake
/// domain+liveness -> participant domain+liveness -> linked-event
/// liveness (events table; chronicle PK pairs) -> `scope_anchor`
/// grammar+liveness -> `chapter_ref` grammar-only -> INSERT.
///
/// Status is set explicitly here and NEVER updated afterwards (0008-
/// D2: status changes are §9 chronicle events, not in-place edits).
/// Shape of `linked_events` is type-enforced by the [`LinkedEventRef`]
/// parameter — only liveness is gated at write time.
#[allow(clippy::too_many_arguments)] // 9 params per the §5.1 surface (brief D4); create_character's 11-param precedent
pub fn create_arc(
    store: &Store,
    id: &EntityId,
    status: &ArcStatus,
    stakes: &[EntityId],
    participants: &[EntityId],
    linked_events: &[LinkedEventRef],
    scope_anchor: Option<&EntityId>,
    chapter_ref: Option<&EntityId>,
    visibility: Visibility,
) -> Result<Arc, ArcError> {
    if id.domain() != "arc" {
        return Err(ArcError::BadArcId {
            raw: id.as_str().to_string(),
        });
    }
    if arc_exists(store, id)? {
        // Duplicate ids ride the shared id machinery (brief D3):
        // IdError::DuplicateId names the clashing id verbatim.
        return Err(crate::ids::IdError::DuplicateId { id: id.clone() }.into());
    }
    if stakes.is_empty() {
        return Err(ArcError::EmptyStakes);
    }
    for stake in stakes {
        gate_stake(store, id, stake)?;
    }
    for participant in participants {
        gate_participant(store, id, participant)?;
    }
    for linked in linked_events {
        gate_linked_event(store, id, linked)?;
    }
    if let Some(anchor) = scope_anchor {
        gate_scope_anchor(store, id, anchor)?;
    }
    if let Some(chapter) = chapter_ref {
        gate_chapter_ref(chapter)?;
    }
    let stakes_json = serde_json::to_string(stakes).map_err(|e| {
        ArcError::Store(crate::store::StoreError::Sql(format!(
            "stakes serialization failed: {e}"
        )))
    })?;
    let participants_json = serde_json::to_string(participants).map_err(|e| {
        ArcError::Store(crate::store::StoreError::Sql(format!(
            "participants serialization failed: {e}"
        )))
    })?;
    let linked_json =
        serde_json::Value::Array(linked_events.iter().map(LinkedEventRef::to_json).collect())
            .to_string();
    store.query(
        "INSERT INTO arcs \
         (arc_id, status, stakes, participants, linked_events, \
          scope_anchor, chapter_ref, visibility) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(id.as_str().to_string()),
            Value::Text(status.as_str().to_string()),
            Value::Text(stakes_json),
            Value::Text(participants_json),
            Value::Text(linked_json),
            scope_anchor
                .map(|a| Value::Text(a.as_str().to_string()))
                .unwrap_or(Value::Null),
            chapter_ref
                .map(|c| Value::Text(c.as_str().to_string()))
                .unwrap_or(Value::Null),
            Value::Text(visibility.as_text().to_string()),
        ],
    )?;
    Ok(Arc {
        id: id.clone(),
        status: status.clone(),
        stakes: stakes.to_vec(),
        participants: participants.to_vec(),
        linked_events: linked_events.to_vec(),
        scope_anchor: scope_anchor.cloned(),
        chapter_ref: chapter_ref.cloned(),
        visibility,
    })
}

// --- read surface ----------------------------------------------------------------

/// Fetch one arc by id (§5.1). `audience` `None` = GM view (no
/// filtering); `Some(audience)` hides `gm`-tagged arcs
/// ([`Visibility::visible_to_audience`]; orgs `get_org` precedent —
/// the layer FILTERS, never deletes). Absent id = `Ok(None)`.
pub fn get_arc(
    store: &Store,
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
pub fn list_arcs(store: &Store, audience: Option<Visibility>) -> Result<Vec<Arc>, ArcError> {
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

// --- update surface -----------------------------------------------------------------

/// Update an arc's mutable field groups (§5.1). Patch semantics:
///
/// * `None` leaves the field group UNCHANGED; `Some` replaces it.
/// * Nullable columns (`scope_anchor`/`chapter_ref`) use the
///   `Option<Option<&EntityId>>` encoding: `Some(None)` CLEARS the
///   column to NULL, `Some(Some(id))` sets it (full gate re-run),
///   `None` keeps.
/// * Provided values get the FULL create-time gate re-run (domain +
///   liveness; `stakes` also re-runs the [`ArcError::EmptyStakes`]
///   guard — an arc never becomes prose-only).
/// * NO status parameter — status is FROZEN at creation (0008-D2);
///   the column is never written here.
///
/// One UPDATE per present field group (single-statement query channel;
/// characters `update_state` precedent). Returns the updated arc.
#[allow(clippy::too_many_arguments)] // 8 params per the §5.1 surface (brief D4); characters update-fn precedent
pub fn update_arc(
    store: &Store,
    id: &EntityId,
    stakes: Option<&[EntityId]>,
    participants: Option<&[EntityId]>,
    linked_events: Option<&[LinkedEventRef]>,
    scope_anchor: Option<Option<&EntityId>>,
    chapter_ref: Option<Option<&EntityId>>,
    visibility: Option<Visibility>,
) -> Result<Arc, ArcError> {
    // Fetch-mutable pattern (characters fetch_mutable precedent):
    // absent rows refuse with the named UnknownArc error; arcs have no
    // baseline layer, so there is NO immutability guard (0008-D7).
    if fetch_raw(store, id)?.is_none() {
        return Err(ArcError::UnknownArc {
            id: id.as_str().to_string(),
        });
    }
    if let Some(stakes) = stakes {
        if stakes.is_empty() {
            return Err(ArcError::EmptyStakes);
        }
        for stake in stakes {
            gate_stake(store, id, stake)?;
        }
    }
    if let Some(participants) = participants {
        for participant in participants {
            gate_participant(store, id, participant)?;
        }
    }
    if let Some(linked_events) = linked_events {
        for linked in linked_events {
            gate_linked_event(store, id, linked)?;
        }
    }
    if let Some(Some(anchor)) = scope_anchor {
        gate_scope_anchor(store, id, anchor)?;
    }
    if let Some(Some(chapter)) = chapter_ref {
        gate_chapter_ref(chapter)?;
    }
    if let Some(stakes) = stakes {
        let json = serde_json::to_string(stakes).map_err(|e| {
            ArcError::Store(crate::store::StoreError::Sql(format!(
                "stakes serialization failed: {e}"
            )))
        })?;
        store.query(
            "UPDATE arcs SET stakes = ? WHERE arc_id = ?",
            &[Value::Text(json), Value::Text(id.as_str().to_string())],
        )?;
    }
    if let Some(participants) = participants {
        let json = serde_json::to_string(participants).map_err(|e| {
            ArcError::Store(crate::store::StoreError::Sql(format!(
                "participants serialization failed: {e}"
            )))
        })?;
        store.query(
            "UPDATE arcs SET participants = ? WHERE arc_id = ?",
            &[Value::Text(json), Value::Text(id.as_str().to_string())],
        )?;
    }
    if let Some(linked_events) = linked_events {
        let json =
            serde_json::Value::Array(linked_events.iter().map(LinkedEventRef::to_json).collect())
                .to_string();
        store.query(
            "UPDATE arcs SET linked_events = ? WHERE arc_id = ?",
            &[Value::Text(json), Value::Text(id.as_str().to_string())],
        )?;
    }
    if let Some(scope_anchor) = scope_anchor {
        // Some(None) clears to NULL; Some(Some(id)) sets (gated above).
        let value = scope_anchor
            .map(|a| Value::Text(a.as_str().to_string()))
            .unwrap_or(Value::Null);
        store.query(
            "UPDATE arcs SET scope_anchor = ? WHERE arc_id = ?",
            &[value, Value::Text(id.as_str().to_string())],
        )?;
    }
    if let Some(chapter_ref) = chapter_ref {
        let value = chapter_ref
            .map(|c| Value::Text(c.as_str().to_string()))
            .unwrap_or(Value::Null);
        store.query(
            "UPDATE arcs SET chapter_ref = ? WHERE arc_id = ?",
            &[value, Value::Text(id.as_str().to_string())],
        )?;
    }
    if let Some(visibility) = visibility {
        store.query(
            "UPDATE arcs SET visibility = ? WHERE arc_id = ?",
            &[
                Value::Text(visibility.as_text().to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    fetch_raw(store, id)?.ok_or_else(|| ArcError::UnknownArc {
        id: id.as_str().to_string(),
    })
}

// --- retirement -----------------------------------------------------------------------

/// Retire an arc: hard DELETE + tombstone (characters `retire_character`
/// precedent; the brief's "retirement, not deletion" names the
/// SEMANTICS: tombstoned retirement reports as `retired`, unlike a
/// silent delete which would report `missing`). Unknown id refuses with
/// [`ArcError::UnknownArc`] and mints NO tombstone — otherwise a ref to
/// a never-existent id would misclassify Retired instead of Missing
/// (§1.2).
///
/// Reason-string choice (recorded): the brief pins the 2-param surface
/// `retire_arc(store, id)` while [`tombstone::add`] requires a reason,
/// so the tombstone carries a FIXED reason ([`RETIRE_REASON`]) rather
/// than a caller-supplied one — the brief's signature wins over the
/// every-retire-takes-a-reason precedent.
pub fn retire_arc(store: &Store, id: &EntityId) -> Result<(), ArcError> {
    if !arc_exists(store, id)? {
        return Err(ArcError::UnknownArc {
            id: id.as_str().to_string(),
        });
    }
    store.query(
        "DELETE FROM arcs WHERE arc_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    tombstone::add(store, id, RETIRE_REASON).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => ArcError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => ArcError::Id(e),
    })?;
    Ok(())
}

/// Fixed tombstone reason for arc retirement (see [`retire_arc`]).
const RETIRE_REASON: &str = "arc retired";

// --- two-pass load-time dangling report (§1.2/§1.8) ---------------------------------

/// Pass-1 live-id set: characters ∪ orgs ∪ scope instances ∪ events
/// (cross-table union precedent: edges `dangling_report` + event
/// `live_event_ids`). Corrupt rows refuse loudly; duplicate ids are
/// impossible (PKs) — [`crate::ids::index_ids`] would name one as a
/// data bug.
fn live_ref_ids(store: &Store) -> Result<IdIndex, ArcError> {
    let mut ids: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT id FROM characters ORDER BY id", &[])? {
        ids.push(parse_id_cell(&text(&row, 0, "id")?, "characters.id")?);
    }
    for row in store.query("SELECT org_id FROM orgs ORDER BY org_id", &[])? {
        ids.push(parse_id_cell(&text(&row, 0, "org_id")?, "orgs.org_id")?);
    }
    for row in store.query(
        "SELECT instance_id FROM scope_instances ORDER BY instance_id",
        &[],
    )? {
        ids.push(parse_id_cell(
            &text(&row, 0, "instance_id")?,
            "scope_instances.instance_id",
        )?);
    }
    for row in store.query("SELECT event_id FROM events ORDER BY event_id", &[])? {
        ids.push(parse_id_cell(
            &text(&row, 0, "event_id")?,
            "events.event_id",
        )?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

/// Pass-1 live set + pass-2 report (characters `dangling_report` +
/// edges dangling precedents): for every arc row, refs = `stakes`
/// scope/org/char entries + `participants` + linked-event `event.*`
/// entries + `scope_anchor`; resolved against the union live id set
/// (chars ∪ orgs ∪ scope instances ∪ events) and the tombstone index —
/// retired ≠ missing ([`crate::ids::find_dangling`]).
///
/// EXCLUDED (named, never silent):
///
/// * `chapter_ref` — GRAMMAR-ONLY seam (0008-D6): no existence gate,
///   so a missing chapter row is legal data, not a dangling ref
///   (edges `belief_ref` exclusion precedent).
/// * `pred.*` stakes — no liveness table exists until T8/T9 (T5;
///   store/event.rs pred skip).
/// * linked chronicle `(pass_id, step_seq)` pairs — the derived record
///   id `{pass_id}#{step_seq}` is NOT an `EntityId` (no domain
///   segment), and the shared report entry type carries `EntityId`s
///   (`ids/` is frozen for this task), so pairs cannot enter the
///   EntityId-shaped report. Enforcement lives at WRITE time instead:
///   [`create_arc`]/[`update_arc`] gate every chronicle pair against
///   the `chronicle` PK ([`ArcError::UnknownChronicleRef`]), and
///   chronicle is append-only (no retirement), so a pair is Live or
///   Missing only — a stored Missing pair is already impossible.
///
/// Non-fatal: data stays readable alongside the report; corrupt cells
/// refuse loudly.
pub fn dangling_report(store: &Store) -> Result<crate::ids::DanglingReport, ArcError> {
    let live = live_ref_ids(store)?;
    let mut refs: Vec<EntityId> = Vec::new();
    for row in store.query(
        "SELECT stakes, participants, linked_events, scope_anchor FROM arcs ORDER BY arc_id",
        &[],
    )? {
        for stake in parse_stakes(&text(&row, 0, "stakes")?)? {
            // pred.* excluded (T5) — no liveness table until T8/T9.
            if matches!(stake.domain(), "scope" | "org" | "char") {
                refs.push(stake);
            }
        }
        for participant in parse_participants(&text(&row, 1, "participants")?)? {
            refs.push(participant);
        }
        for linked in parse_linked_events(&text(&row, 2, "linked_events")?)? {
            if let LinkedEventRef::Event(event_id) = linked {
                refs.push(event_id);
            }
            // chronicle pairs excluded from the EntityId-shaped report
            // (write-time PK gate — see the fn doc comment).
        }
        if let Some(raw) = opt_text(&row, 3, "scope_anchor")? {
            refs.push(
                EntityId::parse(&raw).map_err(|_| ArcError::BadScopeAnchor { raw: raw.clone() })?,
            );
        }
        // chapter_ref is NOT read: grammar-only seam, excluded (0008-D6).
    }
    let tombstoned = tombstone::index(store).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => ArcError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => ArcError::Id(e),
    })?;
    Ok(ids::find_dangling(refs.iter(), &live, &tombstoned))
}

// --- status mutator write (T11 §2.1) ---------------------------------------------

/// Update ONLY the `status` column (the T11 mutator's write path —
/// the first status writer since the 0008-D1/D2 freeze). Legality +
/// the chronicle event are owned by [`super::mutator`]; this is the
/// raw column write inside the mutator's transaction (update_arc's
/// raw-UPDATE precedent — no row-count guard: the mutator's validate
/// gate fetched the row first, and the store's single-writer contract
/// makes a concurrent delete unrepresentable).
pub(super) fn set_status(store: &Store, id: &EntityId, status: &ArcStatus) -> Result<(), ArcError> {
    store.query(
        "UPDATE arcs SET status = ? WHERE arc_id = ?",
        &[
            Value::Text(status.as_str().to_string()),
            Value::Text(id.as_str().to_string()),
        ],
    )?;
    Ok(())
}
