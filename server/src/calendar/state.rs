//! Calendar state (task 0006-T7, §3.4): the store-backed side of the
//! calendar — declaration records, the play-state current date, and
//! calendar-app style day entries holding `event.*` references. Free
//! functions taking `&Store` (rules/dal.rs layout precedent: state access
//! lives IN the calendar module; the store layer only calls
//! [`ensure_tables`] for lifecycle convergence). Pure-logic date
//! arithmetic stays in [`super::date`](crate::calendar::date); this module
//! never re-implements it — the rollover predicate defers to the T2
//! structure declaration.

use crate::ids::{self, EntityId};
use crate::store::Store;
use crate::tombstone;
use doltlite::{Row, Value};

use super::errors::CalendarStateError;
use super::structure::CalendarStructure;

// --- DDL (additive only; existing tables untouched) --------------------------

/// Calendar state table statements (task 0006-T7). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by [`ensure_tables`]
/// (OQ-2 ruling B pattern, cf. the rules/events convergence steps). One
/// statement per entry — the surface reaches the store through the public
/// query channel, which prepares a single statement per call.
pub(super) const CAL_TABLE_DDL: [&str; 3] = [
    "CREATE TABLE IF NOT EXISTS cal_declarations (
        cal_id TEXT PRIMARY KEY,
        structure TEXT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS calendar_state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        current_day INTEGER NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS calendar_entries (
        entry_day INTEGER NOT NULL,
        event_id TEXT NOT NULL,
        PRIMARY KEY (entry_day, event_id)
    )",
];

/// Converge the calendar-state tables (idempotent; safe on every open).
pub fn ensure_tables(store: &Store) -> Result<(), CalendarStateError> {
    for ddl in CAL_TABLE_DDL {
        store.query(ddl, &[])?;
    }
    Ok(())
}

// --- helpers ------------------------------------------------------------------

fn parse_id(raw: &str) -> Result<EntityId, CalendarStateError> {
    EntityId::parse(raw).map_err(|_| CalendarStateError::MalformedId {
        raw: raw.to_string(),
    })
}

fn text(row: &Row, idx: usize, column: &str) -> Result<String, CalendarStateError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| CalendarStateError::CorruptStructure {
            raw: format!("missing or non-text column {column}"),
        })
}

/// Parse a stored structure blob; a corrupt cell is a NAMED error (the
/// T6 N3 split: dangling refs are collected by the report and never
/// fatal, but corrupt structure cells surface by name on read).
fn parse_structure(raw: &str) -> Result<CalendarStructure, CalendarStateError> {
    serde_json::from_str(raw).map_err(|e| CalendarStateError::CorruptStructure {
        raw: format!("{e}"),
    })
}

fn serialize_structure(s: &CalendarStructure) -> Result<String, CalendarStateError> {
    serde_json::to_string(s).map_err(|e| CalendarStateError::CorruptStructure {
        raw: format!("{e}"),
    })
}

// --- declarations (§3.4: the selected module's structure as a record) --------

/// Declare a calendar structure under a `cal.*` id. Rejects ids outside
/// the `cal` domain and duplicate declarations by name.
pub fn declare_calendar(
    store: &Store,
    id: &EntityId,
    structure: &CalendarStructure,
) -> Result<(), CalendarStateError> {
    if id.domain() != "cal" {
        return Err(CalendarStateError::MalformedId {
            raw: id.as_str().to_string(),
        });
    }
    if declaration_exists(store, id)? {
        return Err(CalendarStateError::DuplicateDeclaration {
            cal_id: id.as_str().to_string(),
        });
    }
    let blob = serialize_structure(structure)?;
    store.query(
        "INSERT INTO cal_declarations (cal_id, structure) VALUES (?, ?)",
        &[Value::Text(id.as_str().to_string()), Value::Text(blob)],
    )?;
    Ok(())
}

/// Read one declaration; `None` when the id was never declared. The
/// stored blob parses through serde — a corrupt cell is a named error,
/// never a silent default.
pub fn get_declaration(
    store: &Store,
    id: &EntityId,
) -> Result<Option<CalendarStructure>, CalendarStateError> {
    let rows = store.query(
        "SELECT structure FROM cal_declarations WHERE cal_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    match rows.first() {
        Some(row) => Ok(Some(parse_structure(&text(row, 0, "structure")?)?)),
        None => Ok(None),
    }
}

/// Every declared calendar id, in store order (declaration order for
/// SQLite rowids under the TEXT primary key).
pub fn list_calendars(store: &Store) -> Result<Vec<EntityId>, CalendarStateError> {
    let rows = store.query("SELECT cal_id FROM cal_declarations ORDER BY rowid", &[])?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(parse_id(&text(&row, 0, "cal_id")?)?);
    }
    Ok(out)
}

fn declaration_exists(store: &Store, id: &EntityId) -> Result<bool, CalendarStateError> {
    let rows = store.query(
        "SELECT 1 FROM cal_declarations WHERE cal_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

// --- play state (§3.4: the current date as a module day number) --------------

/// The play-state current day, or `None` before [`init_play_state`].
pub fn get_current_day(store: &Store) -> Result<Option<i64>, CalendarStateError> {
    let rows = store.query("SELECT current_day FROM calendar_state WHERE id = 1", &[])?;
    match rows.first() {
        Some(row) => match row.get(0) {
            Some(v) => Ok(Some(v.as_i64().ok_or_else(|| {
                CalendarStateError::CorruptStructure {
                    raw: "current_day is not an integer".to_string(),
                }
            })?)),
            None => Ok(None),
        },
        None => Ok(None),
    }
}

/// Initialize (or re-initialize) the play state at `day`. Idempotent
/// REPLACE semantics; negative days rejected by name.
pub fn init_play_state(store: &Store, day: i64) -> Result<(), CalendarStateError> {
    if day < 0 {
        return Err(CalendarStateError::BadDay { day });
    }
    store.query(
        "INSERT OR REPLACE INTO calendar_state (id, current_day) VALUES (1, ?)",
        &[Value::Integer(day)],
    )?;
    Ok(())
}

/// Advance the play state by `by` days and return the new day. Zero and
/// `i64` overflow are rejected by name; the result may never go negative;
/// the state must be initialized first.
pub fn advance_day(store: &Store, by: i64) -> Result<i64, CalendarStateError> {
    if by == 0 {
        return Err(CalendarStateError::NoAdvance);
    }
    let current = get_current_day(store)?.ok_or(CalendarStateError::UninitializedState)?;
    let next = current
        .checked_add(by)
        .ok_or(CalendarStateError::Overflow { day: current })?;
    if next < 0 {
        return Err(CalendarStateError::BadDay { day: next });
    }
    store.query(
        "UPDATE calendar_state SET current_day = ? WHERE id = 1",
        &[Value::Integer(next)],
    )?;
    Ok(next)
}

/// Day-rollover predicate (§3.4, no tick implementation): TRUE iff the
/// play state has crossed the first year boundary of the declared
/// structure `cal_id` — i.e. the stored day sits at or past
/// `year_length()`. Defers to the T2 declaration (the same `year_length`
/// the pure-logic [`Date`](super::date::Date) arithmetic derives from),
/// so the predicate provably agrees with it; tests pin the agreement.
pub fn rollover_happened(store: &Store, cal_id: &EntityId) -> Result<bool, CalendarStateError> {
    let structure =
        get_declaration(store, cal_id)?.ok_or_else(|| CalendarStateError::UndeclaredModule {
            cal_id: cal_id.as_str().to_string(),
        })?;
    let day = get_current_day(store)?.ok_or(CalendarStateError::UninitializedState)?;
    Ok(day >= i64::from(structure.year_length()))
}

// --- day entries (calendar-app style: a day holds event.* references) --------

/// Place `event_id` on `day`. Apply-time gate (§1.2): the id must be an
/// `event.*` reference AND a live event record must exist — both rejected
/// by name before any row is written. Duplicate placements are rejected
/// at insert time by the composite key (the placement's identity, D6);
/// that rejection surfaces as a [`CalendarStateError::Store`] error.
pub fn schedule_event(
    store: &Store,
    day: i64,
    event_id: &EntityId,
) -> Result<(), CalendarStateError> {
    if day < 0 {
        return Err(CalendarStateError::BadDay { day });
    }
    if event_id.domain() != "event" {
        return Err(CalendarStateError::BadRefDomain {
            raw: event_id.as_str().to_string(),
        });
    }
    if !event_exists(store, event_id)? {
        return Err(CalendarStateError::UnknownEvent {
            event_id: event_id.as_str().to_string(),
        });
    }
    store.query(
        "INSERT INTO calendar_entries (entry_day, event_id) VALUES (?, ?)",
        &[
            Value::Integer(day),
            Value::Text(event_id.as_str().to_string()),
        ],
    )?;
    Ok(())
}

/// Remove a placement. Placements-only semantics (D6): the event record
/// and its tombstones are untouched — an entry pointing at a deleted
/// event is the dangling report's job, not this function's.
pub fn unschedule_event(
    store: &Store,
    day: i64,
    event_id: &EntityId,
) -> Result<(), CalendarStateError> {
    store.query(
        "DELETE FROM calendar_entries WHERE entry_day = ? AND event_id = ?",
        &[
            Value::Integer(day),
            Value::Text(event_id.as_str().to_string()),
        ],
    )?;
    Ok(())
}

/// Every event reference placed on `day`, ordered by event id (the
/// deterministic order the T11 read path serves).
pub fn entries_for_day(store: &Store, day: i64) -> Result<Vec<EntityId>, CalendarStateError> {
    let rows = store.query(
        "SELECT event_id FROM calendar_entries WHERE entry_day = ? ORDER BY event_id",
        &[Value::Integer(day)],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(parse_id(&text(&row, 0, "event_id")?)?);
    }
    Ok(out)
}

fn event_exists(store: &Store, id: &EntityId) -> Result<bool, CalendarStateError> {
    let rows = store.query(
        "SELECT 1 FROM events WHERE event_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

// --- two-pass policy, load-time pass (§1.2 REUSED from ids/dangling.rs) ------

/// Load-time dangling report for calendar entries: collects ALL unresolved
/// `event.*` refs in ONE report — refs to live events leave no entry;
/// refs to tombstoned events classify Retired; refs to neither classify
/// Missing. Never fatal (a malformed stored cell is a named error, the
/// T6 N3 split); retired ≠ missing. The apply-time gate already stopped
/// bad refs at write time; this pass catches records deleted underneath.
pub fn dangling_report(store: &Store) -> Result<crate::ids::DanglingReport, CalendarStateError> {
    let mut live: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT event_id FROM events ORDER BY event_id", &[])? {
        live.push(parse_id(&text(&row, 0, "event_id")?)?);
    }
    let mut refs: Vec<EntityId> = Vec::new();
    for row in store.query(
        "SELECT event_id FROM calendar_entries ORDER BY entry_day, event_id",
        &[],
    )? {
        refs.push(parse_id(&text(&row, 0, "event_id")?)?);
    }
    let tombstoned = tombstone::index(store).map_err(|e| match e {
        tombstone::TombstoneError::Store(e) => CalendarStateError::Store(e),
        tombstone::TombstoneError::Id(e) => CalendarStateError::Id(e),
    })?;
    Ok(ids::find_dangling(
        refs.iter(),
        &ids::index_ids(live.iter())?,
        &tombstoned,
    ))
}

// --- manifest selection validation (§3.4; wiring lands with T9) --------------

/// Validate the manifest's calendar selection: `selections.calendar_module`
/// must exist AND name a declared calendar in this store. The manifest
/// table is read through this module's own SQL (the OQ-2 kv table is
/// stable); the creation-flow call site lands with T9 baseline
/// materialization, when declarations are guaranteed present.
pub fn validate_manifest_selection(store: &Store) -> Result<(), CalendarStateError> {
    let rows = store.query(
        "SELECT value FROM manifest WHERE key = ?",
        &[Value::Text("selections.calendar_module".to_string())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CalendarStateError::MissingSelection);
    };
    let selected = text(row, 0, "value")?;
    let id = parse_id(&selected)?;
    if declaration_exists(store, &id)? {
        Ok(())
    } else {
        Err(CalendarStateError::UndeclaredModule { cal_id: selected })
    }
}
