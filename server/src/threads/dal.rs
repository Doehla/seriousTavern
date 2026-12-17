//! The threads DAL (§5.2, task 0008-T2): DDL, CRUD surface,
//! visibility-filtered reads, retirement, the derived deadline-status
//! view, and the two-pass load-time dangling report. Free functions
//! over `&Store` (arcs/dal.rs style) — this module owns ALL thread
//! SQL; the store layer only calls [`ensure_tables`] for lifecycle
//! convergence.
//!
//! Status and `clock_size` are FROZEN at creation (0008-D1/D2):
//! [`update_thread`] has no status/clock_size parameter — status
//! changes are §9 chronicle events, and the W-tool mutator pipeline is
//! deferred; the typed columns are the seam for that future work.
//! Retirement is a hard delete + tombstone (characters precedent).

use crate::calendar::Date;
use crate::ids::{self, EntityId, IdIndex};
use crate::store::Store;
use crate::tombstone;
use crate::visibility::Visibility;
use doltlite::{Row, Value};

use super::error::ThreadError;
use super::types::{DeadlineStatus, ObjectiveCondition, Thread, ThreadDeadline, ThreadStatus};

// --- DDL (additive only; existing tables untouched) --------------------------

/// The `threads` table statement (task 0008-T2, §5.2). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by [`ensure_tables`]
/// (arcs/dal.rs precedent). One statement per entry — the public query
/// channel prepares a single statement per call. NO `filled` column —
/// the clock fill is a derived projection, never stored (0008-D3). No
/// timestamp/provenance/tombstone columns (0008-D1; retirement rides
/// the shared tombstone table). No `chapter_ref` (0008-D6: the
/// `chapter.*` seam is arcs-scoped — tension T2).
pub(super) const THREADS_TABLE_DDL: [&str; 1] = [
    "CREATE TABLE IF NOT EXISTS threads (thread_id TEXT PRIMARY KEY, status TEXT NOT NULL, objective TEXT NOT NULL DEFAULT '[]', giver TEXT NOT NULL, participants TEXT NOT NULL DEFAULT '[]', clock_size INTEGER NOT NULL, deadline_event TEXT, scheduled_day INTEGER, window_start INTEGER, window_end INTEGER, visibility TEXT NOT NULL)",
];

/// Column list shared by every SELECT (row indices are positional —
/// must match the DDL column order).
const SELECT_COLUMNS: &str = "thread_id, status, objective, giver, participants, clock_size, deadline_event, scheduled_day, window_start, window_end, visibility";

/// Ensure the `threads` table exists (store lifecycle convergence).
pub fn ensure_tables(store: &Store) -> Result<(), ThreadError> {
    for statement in THREADS_TABLE_DDL {
        store.query(statement, &[])?;
    }
    Ok(())
}

// --- row helpers (strict; corrupt rows refuse loudly) -------------------------

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, arcs row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, ThreadError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            ThreadError::Store(crate::store::StoreError::Sql(format!(
                "thread row missing `{column}` cell"
            )))
        })
}

/// Optional text-or-null cell (nullable refs; present-but-not-text is a
/// corrupt row — arcs `opt_text` precedent).
fn opt_text(row: &Row, idx: usize, column: &str) -> Result<Option<String>, ThreadError> {
    match row.get(idx) {
        Some(Value::Text(s)) => Ok(Some(s.clone())),
        Some(Value::Null) | None => Ok(None),
        _ => Err(ThreadError::Store(crate::store::StoreError::Sql(format!(
            "thread row column `{column}` is neither text nor null"
        )))),
    }
}

/// Non-null integer cell (missing/typed-wrong = corrupt row).
fn int(row: &Row, idx: usize, column: &str) -> Result<i64, ThreadError> {
    row.get(idx).and_then(|v| v.as_i64()).ok_or_else(|| {
        ThreadError::Store(crate::store::StoreError::Sql(format!(
            "thread row column `{column}` is not an integer"
        )))
    })
}

/// Optional integer-or-null cell (nullable day columns; present-but-
/// not-integer is a corrupt row — events §3.6 day-column precedent).
fn opt_int(row: &Row, idx: usize, column: &str) -> Result<Option<i64>, ThreadError> {
    match row.get(idx) {
        Some(Value::Integer(v)) => Ok(Some(*v)),
        Some(Value::Null) | None => Ok(None),
        _ => Err(ThreadError::Store(crate::store::StoreError::Sql(format!(
            "thread row column `{column}` is neither integer nor null"
        )))),
    }
}

/// Parse a stored id cell; unparseable = corrupt data (structural
/// refusal — the cell carries no giver/participant context, so it
/// refuses as a store-level data bug, arcs `parse_id_cell` precedent).
fn parse_id_cell(raw: &str, column: &str) -> Result<EntityId, ThreadError> {
    EntityId::parse(raw).map_err(|_| {
        ThreadError::Store(crate::store::StoreError::Sql(format!(
            "thread row column `{column}` is not a valid id: `{raw}`"
        )))
    })
}

/// Parse a stored status cell (named [`ThreadError::InvalidStatus`]).
fn parse_status(raw: &str) -> Result<ThreadStatus, ThreadError> {
    ThreadStatus::parse(raw).ok_or_else(|| ThreadError::InvalidStatus {
        raw: raw.to_string(),
    })
}

/// Parse a stored visibility cell (named [`ThreadError::BadVisibility`]).
fn parse_visibility(raw: &str) -> Result<Visibility, ThreadError> {
    Visibility::parse(raw).ok_or_else(|| ThreadError::BadVisibility {
        raw: raw.to_string(),
    })
}

/// Parse a stored `objective` cell: the ORDERED JSON array of
/// discriminated conditions (§5.2 — array order IS list order). Non-
/// JSON, non-array, or a malformed entry = corrupt row
/// ([`ThreadError::BadObjective`]).
fn parse_objective(raw: &str) -> Result<Vec<ObjectiveCondition>, ThreadError> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| ThreadError::BadObjective {
            raw: raw.to_string(),
        })?;
    let arr = value.as_array().ok_or_else(|| ThreadError::BadObjective {
        raw: raw.to_string(),
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        out.push(
            ObjectiveCondition::from_json(entry).map_err(|_| ThreadError::BadObjective {
                raw: entry.to_string(),
            })?,
        );
    }
    Ok(out)
}

/// Parse a stored `participants` cell (same ordered-array contract as
/// [`parse_objective`]; corrupt rows refuse as
/// [`ThreadError::BadParticipantRef`]).
fn parse_participants(raw: &str) -> Result<Vec<EntityId>, ThreadError> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| ThreadError::BadParticipantRef {
            raw: raw.to_string(),
        })?;
    let arr = value
        .as_array()
        .ok_or_else(|| ThreadError::BadParticipantRef {
            raw: raw.to_string(),
        })?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let s = entry
            .as_str()
            .ok_or_else(|| ThreadError::BadParticipantRef {
                raw: entry.to_string(),
            })?;
        let parsed = EntityId::parse(s)
            .map_err(|_| ThreadError::BadParticipantRef { raw: s.to_string() })?;
        // Read-side domain enforcement (§5.2: participants are char/org
        // only) — a stored out-of-domain participant is a corrupt cell.
        if parsed.domain() != "char" && parsed.domain() != "org" {
            return Err(ThreadError::BadParticipantRef { raw: s.to_string() });
        }
        out.push(parsed);
    }
    Ok(out)
}

/// Parse the deadline column group (raw cells → [`ThreadDeadline`]).
///
/// Legal shapes: ALL-NULL (`Ok(None)`), event-link-only
/// (`deadline_event` set, no scheduling column), or data-only
/// (`scheduled_day` set, optional window columns). Refusals, in order:
///
/// * [`ThreadError::BadDeadlineConflict`] — an event link AND ANY
///   scheduling column (the two §5.2 representations are mutually
///   exclusive; window columns count as scheduling data).
/// * [`ThreadError::BadDeadline`] — a window column present WITHOUT the
///   `scheduled_day` it qualifies, or a `deadline_event` cell outside
///   the `event.*` domain (corrupt row).
/// * [`ThreadError::BadDeadlineDay`] — a negative day number (day
///   numbers never precede the epoch, §3.4).
/// * [`ThreadError::BadDeadlineWindow`] — window start after window
///   end (events §3.6 window precedent).
///
/// Read-side only: the typed [`ThreadDeadline`] makes every refused
/// shape unrepresentable at the write boundary (D5).
fn parse_deadline(
    deadline_event: Option<String>,
    scheduled_day: Option<i64>,
    window_start: Option<i64>,
    window_end: Option<i64>,
) -> Result<Option<ThreadDeadline>, ThreadError> {
    if deadline_event.is_some()
        && (scheduled_day.is_some() || window_start.is_some() || window_end.is_some())
    {
        return Err(ThreadError::BadDeadlineConflict);
    }
    if let Some(raw) = deadline_event {
        let parsed = EntityId::parse(&raw).map_err(|_| ThreadError::BadDeadline)?;
        // Read-side domain enforcement: a deadline link is `event.*`
        // only — out-of-domain is a corrupt cell.
        if parsed.domain() != "event" {
            return Err(ThreadError::BadDeadline);
        }
        return Ok(Some(ThreadDeadline::Event(parsed)));
    }
    let Some(day) = scheduled_day else {
        // No deadline at all — but a stray window column is corrupt.
        if window_start.is_some() || window_end.is_some() {
            return Err(ThreadError::BadDeadline);
        }
        return Ok(None);
    };
    let day = Date::try_from_day_number(day).map_err(|_| ThreadError::BadDeadlineDay)?;
    let window_start = window_start
        .map(|d| Date::try_from_day_number(d).map_err(|_| ThreadError::BadDeadlineDay))
        .transpose()?;
    let window_end = window_end
        .map(|d| Date::try_from_day_number(d).map_err(|_| ThreadError::BadDeadlineDay))
        .transpose()?;
    let bad_window = matches!(
        (window_start, window_end),
        (Some(start), Some(end)) if start.day_number() > end.day_number()
    );
    if bad_window {
        return Err(ThreadError::BadDeadlineWindow);
    }
    Ok(Some(ThreadDeadline::Scheduled {
        day,
        window_start,
        window_end,
    }))
}

// --- existence + liveness helpers ----------------------------------------------

/// Thread existence (create-time duplicate guard, arcs
/// `arc_exists` precedent).
pub(super) fn thread_exists(store: &Store, id: &EntityId) -> Result<bool, ThreadError> {
    let rows = store.query(
        "SELECT thread_id FROM threads WHERE thread_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Live character-row check (arcs `char_live` precedent).
fn char_live(store: &Store, id: &EntityId) -> Result<bool, ThreadError> {
    let rows = store.query(
        "SELECT id FROM characters WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Live org-row check.
fn org_live(store: &Store, id: &EntityId) -> Result<bool, ThreadError> {
    let rows = store.query(
        "SELECT org_id FROM orgs WHERE org_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Live event-row check (deadline event links resolve vs `events`).
fn event_live(store: &Store, id: &EntityId) -> Result<bool, ThreadError> {
    let rows = store.query(
        "SELECT event_id FROM events WHERE event_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Chronicle record existence by `(pass_id, step_seq)` PK pair (the
/// derived id `{pass_id}#{step_seq}` is not an `EntityId`, so the pair
/// is queried directly — arcs `chronicle_live` precedent).
fn chronicle_live(store: &Store, pass_id: &str, step_seq: i64) -> Result<bool, ThreadError> {
    let rows = store.query(
        "SELECT id FROM chronicle WHERE pass_id = ? AND step_seq = ?",
        &[Value::Text(pass_id.to_string()), Value::Integer(step_seq)],
    )?;
    Ok(!rows.is_empty())
}

// --- validation gates (grammar first, liveness last) ----------------------------

/// Gate one objective condition (§5.2 "machine-checkable"): `chronicle`
/// conditions resolve against the `chronicle` PK
/// ([`ThreadError::UnknownChronicleObjective`]); `pred` conditions are
/// GRAMMAR-ONLY — no predicate table exists until T8/T9 (tension T1;
/// arcs pred-skip precedent) — so they skip the liveness check.
fn gate_objective(store: &Store, cond: &ObjectiveCondition) -> Result<(), ThreadError> {
    match cond {
        ObjectiveCondition::Chronicle { pass_id, step_seq } => {
            if !chronicle_live(store, pass_id, *step_seq)? {
                return Err(ThreadError::UnknownChronicleObjective {
                    pass_id: pass_id.clone(),
                    step_seq: *step_seq,
                });
            }
            Ok(())
        }
        ObjectiveCondition::Pred(_) => Ok(()),
    }
}

/// Gate `giver` (§5.2: single `char`/`org` ref, liveness-gated —
/// tension T3). Domain grammar first ([`ThreadError::BadGiver`]),
/// liveness second ([`ThreadError::UnknownGiver`]).
fn gate_giver(store: &Store, id: &EntityId, giver: &EntityId) -> Result<(), ThreadError> {
    if giver.domain() != "char" && giver.domain() != "org" {
        return Err(ThreadError::BadGiver {
            raw: giver.as_str().to_string(),
        });
    }
    let live = if giver.domain() == "char" {
        char_live(store, giver)?
    } else {
        org_live(store, giver)?
    };
    if !live {
        return Err(ThreadError::UnknownGiver {
            id: id.as_str().to_string(),
            raw: giver.as_str().to_string(),
        });
    }
    Ok(())
}

/// Gate one participant (§5.2: `char`/`org` only). Grammar first,
/// liveness second; a non-`char`/`org` ref can never resolve either,
/// so it refuses as [`ThreadError::BadParticipantRef`] (grammar)
/// before liveness is considered (arcs `gate_participant` precedent).
fn gate_participant(
    store: &Store,
    id: &EntityId,
    participant: &EntityId,
) -> Result<(), ThreadError> {
    if participant.domain() != "char" && participant.domain() != "org" {
        return Err(ThreadError::BadParticipantRef {
            raw: participant.as_str().to_string(),
        });
    }
    let live = if participant.domain() == "char" {
        char_live(store, participant)?
    } else {
        org_live(store, participant)?
    };
    if !live {
        return Err(ThreadError::UnknownParticipantRef {
            id: id.as_str().to_string(),
            raw: participant.as_str().to_string(),
        });
    }
    Ok(())
}

/// Gate one deadline (§5.2 L868-873): the typed enum makes the
/// both-present conflict unrepresentable, so the write side checks
/// window ordering (`BadDeadlineWindow`) and event-link domain
/// ([`ThreadError::BadDeadline`]) + liveness
/// ([`ThreadError::UnknownDeadlineEvent`]). The linked event's
/// `scheduled_date` IS the deadline; its window is NOT consulted
/// (§5.2 L870-872).
fn gate_deadline(
    store: &Store,
    id: &EntityId,
    deadline: &ThreadDeadline,
) -> Result<(), ThreadError> {
    match deadline {
        ThreadDeadline::Scheduled {
            window_start,
            window_end,
            ..
        } => {
            let bad_window = matches!(
                (window_start, window_end),
                (Some(start), Some(end)) if start.day_number() > end.day_number()
            );
            if bad_window {
                return Err(ThreadError::BadDeadlineWindow);
            }
            Ok(())
        }
        ThreadDeadline::Event(event_id) => {
            if event_id.domain() != "event" {
                return Err(ThreadError::BadDeadline);
            }
            if !event_live(store, event_id)? {
                return Err(ThreadError::UnknownDeadlineEvent {
                    id: id.as_str().to_string(),
                    raw: event_id.as_str().to_string(),
                });
            }
            Ok(())
        }
    }
}

// --- row parsing (strict; corrupt rows refuse loudly) ----------------------------

/// Parse a `threads` row (column order fixed by [`SELECT_COLUMNS`]).
fn parse_thread_row(row: Row) -> Result<Thread, ThreadError> {
    let deadline = parse_deadline(
        opt_text(&row, 6, "deadline_event")?,
        opt_int(&row, 7, "scheduled_day")?,
        opt_int(&row, 8, "window_start")?,
        opt_int(&row, 9, "window_end")?,
    )?;
    let giver_raw = text(&row, 3, "giver")?;
    let giver = parse_id_cell(&giver_raw, "giver")?;
    // Read-side domain enforcement (§5.2: giver is char/org only) —
    // out-of-domain is a corrupt cell.
    if giver.domain() != "char" && giver.domain() != "org" {
        return Err(ThreadError::BadGiver { raw: giver_raw });
    }
    Ok(Thread {
        id: parse_id_cell(&text(&row, 0, "thread_id")?, "thread_id")?,
        status: parse_status(&text(&row, 1, "status")?)?,
        objective: parse_objective(&text(&row, 2, "objective")?)?,
        giver,
        participants: parse_participants(&text(&row, 4, "participants")?)?,
        clock_size: int(&row, 5, "clock_size")?,
        deadline,
        visibility: parse_visibility(&text(&row, 10, "visibility")?)?,
    })
}

/// Fetch one RAW thread row; absent id = `Ok(None)` (not an error).
pub(super) fn fetch_raw(store: &Store, id: &EntityId) -> Result<Option<Thread>, ThreadError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM threads WHERE thread_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    Ok(Some(parse_thread_row(row)?))
}

// --- create -------------------------------------------------------------------------

/// Create a thread (§5.2). Validation order (arcs `create_arc`
/// precedent — grammar first, liveness last): `thread` domain gate ->
/// duplicate-id guard -> [`ThreadError::EmptyObjective`] -> objective
/// liveness (chronicle PK pairs; pred skips, tension T1) -> giver
/// domain+liveness -> participant domain+liveness -> `clock_size >= 1`
/// -> deadline (window order; event-link domain+liveness) -> INSERT.
///
/// Status and `clock_size` are set explicitly here and NEVER updated
/// afterwards (0008-D1/D2: status changes are §9 chronicle events; the
/// W-tool mutator pipeline is deferred).
#[allow(clippy::too_many_arguments)] // 9 params per the §5.2 surface (brief D6); arcs create_arc's 9-param precedent
pub fn create_thread(
    store: &Store,
    id: &EntityId,
    status: &ThreadStatus,
    objective: &[ObjectiveCondition],
    giver: &EntityId,
    participants: &[EntityId],
    clock_size: i64,
    deadline: Option<ThreadDeadline>,
    visibility: Visibility,
) -> Result<Thread, ThreadError> {
    if id.domain() != "thread" {
        return Err(ThreadError::BadThreadId {
            raw: id.as_str().to_string(),
        });
    }
    if thread_exists(store, id)? {
        // Duplicate ids ride the shared id machinery (brief D5):
        // IdError::DuplicateId names the clashing id verbatim.
        return Err(crate::ids::IdError::DuplicateId { id: id.clone() }.into());
    }
    if objective.is_empty() {
        return Err(ThreadError::EmptyObjective);
    }
    for cond in objective {
        gate_objective(store, cond)?;
    }
    gate_giver(store, id, giver)?;
    for participant in participants {
        gate_participant(store, id, participant)?;
    }
    if clock_size < 1 {
        return Err(ThreadError::BadClockSize { value: clock_size });
    }
    if let Some(deadline) = &deadline {
        gate_deadline(store, id, deadline)?;
    }
    let objective_json =
        serde_json::Value::Array(objective.iter().map(ObjectiveCondition::to_json).collect())
            .to_string();
    let participants_json = serde_json::to_string(participants).map_err(|e| {
        ThreadError::Store(crate::store::StoreError::Sql(format!(
            "participants serialization failed: {e}"
        )))
    })?;
    // Deadline column group: event link OR (scheduled day + optional
    // window) — exactly one representation, or all-NULL.
    let (deadline_event, scheduled_day, window_start, window_end) = match &deadline {
        None => (None, None, None, None),
        Some(ThreadDeadline::Event(event_id)) => {
            (Some(event_id.as_str().to_string()), None, None, None)
        }
        Some(ThreadDeadline::Scheduled {
            day,
            window_start,
            window_end,
        }) => (
            None,
            Some(day.day_number()),
            window_start.map(|d| d.day_number()),
            window_end.map(|d| d.day_number()),
        ),
    };
    store.query(
        "INSERT INTO threads \
         (thread_id, status, objective, giver, participants, clock_size, \
          deadline_event, scheduled_day, window_start, window_end, visibility) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(id.as_str().to_string()),
            Value::Text(status.as_str().to_string()),
            Value::Text(objective_json),
            Value::Text(giver.as_str().to_string()),
            Value::Text(participants_json),
            Value::Integer(clock_size),
            deadline_event.map(Value::Text).unwrap_or(Value::Null),
            scheduled_day.map(Value::Integer).unwrap_or(Value::Null),
            window_start.map(Value::Integer).unwrap_or(Value::Null),
            window_end.map(Value::Integer).unwrap_or(Value::Null),
            Value::Text(visibility.as_text().to_string()),
        ],
    )?;
    Ok(Thread {
        id: id.clone(),
        status: status.clone(),
        objective: objective.to_vec(),
        giver: giver.clone(),
        participants: participants.to_vec(),
        clock_size,
        deadline,
        visibility,
    })
}

// --- read surface ----------------------------------------------------------------

/// Fetch one thread by id (§5.2). `audience` `None` = GM view (no
/// filtering); `Some(audience)` hides `gm`-tagged threads
/// ([`Visibility::visible_to_audience`]; arcs `get_arc` precedent —
/// the layer FILTERS, never deletes). Absent id = `Ok(None)`.
pub fn get_thread(
    store: &Store,
    id: &EntityId,
    audience: Option<Visibility>,
) -> Result<Option<Thread>, ThreadError> {
    let Some(record) = fetch_raw(store, id)? else {
        return Ok(None);
    };
    if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
        return Ok(None);
    }
    Ok(Some(record))
}

/// List threads ordered by thread_id (deterministic, §5.2),
/// audience-filtered like [`get_thread`]. NO content filters at T2
/// (minimal surface).
pub fn list_threads(
    store: &Store,
    audience: Option<Visibility>,
) -> Result<Vec<Thread>, ThreadError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM threads ORDER BY thread_id"),
        &[],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let record = parse_thread_row(row)?;
        if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
            continue;
        }
        out.push(record);
    }
    Ok(out)
}

// --- update surface -----------------------------------------------------------------

/// Update a thread's mutable field groups (§5.2). Patch semantics
/// (arcs `update_arc` precedent):
///
/// * `None` leaves the field group UNCHANGED; `Some` replaces it.
/// * The deadline group uses the `Option<Option<ThreadDeadline>>`
///   encoding: `Some(None)` CLEARS all deadline columns to NULL,
///   `Some(Some(deadline))` sets them (full gate re-run), `None`
///   keeps.
/// * Provided values get the FULL create-time gate re-run (grammar +
///   liveness); `objective` also re-runs the [`ThreadError::EmptyObjective`]
///   guard — a thread never becomes prose-only.
/// * NO status/clock_size parameters — both are FROZEN at creation
///   (0008-D1/D2); the columns are never written here.
///
/// One UPDATE per present field group (single-statement query channel;
/// the deadline group is ONE UPDATE covering all four columns — they
/// are a single field group). Returns the updated thread. Deadline is
/// mutable in place at T2 (tension T7: the event path lands later).
#[allow(clippy::too_many_arguments)] // 7 params per the §5.2 surface (brief D6)
pub fn update_thread(
    store: &Store,
    id: &EntityId,
    objective: Option<&[ObjectiveCondition]>,
    giver: Option<&EntityId>,
    participants: Option<&[EntityId]>,
    deadline: Option<Option<ThreadDeadline>>,
    visibility: Option<Visibility>,
) -> Result<Thread, ThreadError> {
    // Fetch-mutable pattern (arcs precedent): absent rows refuse with
    // the named UnknownThread error.
    if fetch_raw(store, id)?.is_none() {
        return Err(ThreadError::UnknownThread {
            id: id.as_str().to_string(),
        });
    }
    if let Some(objective) = objective {
        if objective.is_empty() {
            return Err(ThreadError::EmptyObjective);
        }
        for cond in objective {
            gate_objective(store, cond)?;
        }
    }
    if let Some(giver) = giver {
        gate_giver(store, id, giver)?;
    }
    if let Some(participants) = participants {
        for participant in participants {
            gate_participant(store, id, participant)?;
        }
    }
    if let Some(Some(deadline)) = &deadline {
        gate_deadline(store, id, deadline)?;
    }
    if let Some(objective) = objective {
        let json =
            serde_json::Value::Array(objective.iter().map(ObjectiveCondition::to_json).collect())
                .to_string();
        store.query(
            "UPDATE threads SET objective = ? WHERE thread_id = ?",
            &[Value::Text(json), Value::Text(id.as_str().to_string())],
        )?;
    }
    if let Some(giver) = giver {
        store.query(
            "UPDATE threads SET giver = ? WHERE thread_id = ?",
            &[
                Value::Text(giver.as_str().to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    if let Some(participants) = participants {
        let json = serde_json::to_string(participants).map_err(|e| {
            ThreadError::Store(crate::store::StoreError::Sql(format!(
                "participants serialization failed: {e}"
            )))
        })?;
        store.query(
            "UPDATE threads SET participants = ? WHERE thread_id = ?",
            &[Value::Text(json), Value::Text(id.as_str().to_string())],
        )?;
    }
    if let Some(deadline) = deadline {
        // Some(None) clears all four columns to NULL; Some(Some(dl))
        // sets them (gated above).
        let (deadline_event, scheduled_day, window_start, window_end) = match &deadline {
            None => (None, None, None, None),
            Some(ThreadDeadline::Event(event_id)) => {
                (Some(event_id.as_str().to_string()), None, None, None)
            }
            Some(ThreadDeadline::Scheduled {
                day,
                window_start,
                window_end,
            }) => (
                None,
                Some(day.day_number()),
                window_start.map(|d| d.day_number()),
                window_end.map(|d| d.day_number()),
            ),
        };
        store.query(
            "UPDATE threads SET deadline_event = ?, scheduled_day = ?, window_start = ?, window_end = ? \
             WHERE thread_id = ?",
            &[
                deadline_event.map(Value::Text).unwrap_or(Value::Null),
                scheduled_day.map(Value::Integer).unwrap_or(Value::Null),
                window_start.map(Value::Integer).unwrap_or(Value::Null),
                window_end.map(Value::Integer).unwrap_or(Value::Null),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    if let Some(visibility) = visibility {
        store.query(
            "UPDATE threads SET visibility = ? WHERE thread_id = ?",
            &[
                Value::Text(visibility.as_text().to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    fetch_raw(store, id)?.ok_or_else(|| ThreadError::UnknownThread {
        id: id.as_str().to_string(),
    })
}

// --- retirement -----------------------------------------------------------------------

/// Retire a thread: hard DELETE + tombstone (arcs `retire_arc`
/// precedent; the brief's "retirement, not deletion" names the
/// SEMANTICS: tombstoned retirement reports as `retired`, unlike a
/// silent delete which would report `missing`). Unknown id refuses with
/// [`ThreadError::UnknownThread`] and mints NO tombstone — otherwise a
/// ref to a never-existent id would misclassify Retired instead of
/// Missing (§1.2; retired ≠ missing).
///
/// Reason-string choice (recorded, arcs precedent): the brief pins the
/// 2-param surface `retire_thread(store, id)` while [`tombstone::add`]
/// requires a reason, so the tombstone carries a FIXED reason
/// ([`RETIRE_REASON`]) rather than a caller-supplied one.
pub fn retire_thread(store: &Store, id: &EntityId) -> Result<(), ThreadError> {
    if !thread_exists(store, id)? {
        return Err(ThreadError::UnknownThread {
            id: id.as_str().to_string(),
        });
    }
    store.query(
        "DELETE FROM threads WHERE thread_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    tombstone::add(store, id, RETIRE_REASON).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => ThreadError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => ThreadError::Id(e),
    })?;
    Ok(())
}

/// Fixed tombstone reason for thread retirement (see [`retire_thread`]).
const RETIRE_REASON: &str = "thread retired";

// --- deadline status (D4: derived vs INJECTED current day) -------------------------

/// Derived deadline status (§5.2/§3.6) for `id` against an INJECTED
/// current in-game day — no wall clock, no `calendar_state` read in T2
/// (tension T5/AC7; the future source is `calendar::state::get_current_day`,
/// wired by §7.2/T6). Never stored (0008-D3).
///
/// Derivation: fetch the thread ([`ThreadError::UnknownThread`] absent);
/// no deadline = `Ok(None)`; `Scheduled` => effective day is
/// `window_end` falling back to `scheduled_day`; `Event(id)` => that
/// event's `scheduled_date` (absent event =
/// [`ThreadError::UnknownDeadlineEvent`]; its window is NOT consulted,
/// §5.2 L870-872). `Overdue` iff `current_day > effective_day`, else
/// [`DeadlineStatus::OnTrack`] — the deadline DAY itself is OnTrack
/// (overdue = strictly past the latest acceptable date, §3.6
/// L495-497). `window_start` never makes anything overdue. Comparison/
/// ADJUSTMENT algorithms are §7.2/T6 — T2 lands only the minimal view.
pub fn deadline_status(
    store: &Store,
    id: &EntityId,
    current_day: i64,
) -> Result<Option<DeadlineStatus>, ThreadError> {
    let Some(thread) = fetch_raw(store, id)? else {
        return Err(ThreadError::UnknownThread {
            id: id.as_str().to_string(),
        });
    };
    let Some(deadline) = thread.deadline else {
        return Ok(None);
    };
    let effective_day = match deadline {
        ThreadDeadline::Scheduled {
            day, window_end, ..
        } => window_end.unwrap_or(day).day_number(),
        ThreadDeadline::Event(event_id) => {
            let rows = store.query(
                "SELECT scheduled_date FROM events WHERE event_id = ?",
                &[Value::Text(event_id.as_str().to_string())],
            )?;
            let Some(row) = rows.first() else {
                return Err(ThreadError::UnknownDeadlineEvent {
                    id: id.as_str().to_string(),
                    raw: event_id.as_str().to_string(),
                });
            };
            row.get(0)
                .and_then(|v| v.as_i64())
                .ok_or(ThreadError::BadDeadline)?
        }
    };
    Ok(Some(if current_day > effective_day {
        DeadlineStatus::Overdue
    } else {
        DeadlineStatus::OnTrack
    }))
}

// --- two-pass load-time dangling report (§1.2/§1.8) ---------------------------------

/// Pass-1 live-id set: characters ∪ orgs ∪ events ONLY — NO scope
/// instances (threads carry no scope refs; brief D6). Corrupt rows
/// refuse loudly; duplicate ids are impossible (PKs) —
/// [`crate::ids::index_ids`] would name one as a data bug.
fn live_ref_ids(store: &Store) -> Result<IdIndex, ThreadError> {
    let mut ids: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT id FROM characters ORDER BY id", &[])? {
        ids.push(parse_id_cell(&text(&row, 0, "id")?, "characters.id")?);
    }
    for row in store.query("SELECT org_id FROM orgs ORDER BY org_id", &[])? {
        ids.push(parse_id_cell(&text(&row, 0, "org_id")?, "orgs.org_id")?);
    }
    for row in store.query("SELECT event_id FROM events ORDER BY event_id", &[])? {
        ids.push(parse_id_cell(
            &text(&row, 0, "event_id")?,
            "events.event_id",
        )?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

/// Pass-1 live set + pass-2 report: for every thread row, refs =
/// `giver` + `participants` + `deadline_event`; resolved against the
/// union live id set (chars ∪ orgs ∪ events) and the tombstone index —
/// retired ≠ missing ([`crate::ids::find_dangling`]).
///
/// EXCLUDED (named loudly — tension T6, deliberate):
///
/// * objective `pred.*` conditions — GRAMMAR-ONLY: no predicate liveness
///   table exists until T8/T9 (arcs pred-skip precedent), so a stored
///   pred ref cannot be classified.
/// * objective `chronicle` `(pass_id, step_seq)` pairs — the derived
///   record id `{pass_id}#{step_seq}` is NOT an `EntityId`, and the
///   shared report entry type carries `EntityId`s. Enforcement lives at
///   WRITE time instead: [`create_thread`]/[`update_thread`] gate every
///   chronicle pair against the `chronicle` PK
///   ([`ThreadError::UnknownChronicleObjective`]), and chronicle is
///   append-only (no retirement), so a stored Missing pair is already
///   impossible.
///
/// Non-fatal: data stays readable alongside the report; corrupt cells
/// refuse loudly.
pub fn dangling_report(store: &Store) -> Result<crate::ids::DanglingReport, ThreadError> {
    let live = live_ref_ids(store)?;
    let mut refs: Vec<EntityId> = Vec::new();
    for row in store.query(
        "SELECT giver, participants, deadline_event FROM threads ORDER BY thread_id",
        &[],
    )? {
        let giver_raw = text(&row, 0, "giver")?;
        refs.push(
            EntityId::parse(&giver_raw).map_err(|_| ThreadError::BadGiver {
                raw: giver_raw.clone(),
            })?,
        );
        for participant in parse_participants(&text(&row, 1, "participants")?)? {
            refs.push(participant);
        }
        if let Some(raw) = opt_text(&row, 2, "deadline_event")? {
            refs.push(EntityId::parse(&raw).map_err(|_| ThreadError::BadDeadline)?);
        }
        // objective refs are NOT read: pred.* is grammar-only (T1) and
        // chronicle pairs are not EntityIds (write-time PK gate) — both
        // excluded, named above (T6).
    }
    let tombstoned = tombstone::index(store).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => ThreadError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => ThreadError::Id(e),
    })?;
    Ok(ids::find_dangling(refs.iter(), &live, &tombstoned))
}

// --- status mutator write (T11 §2.1, D1) ------------------------------------------

/// Update ONLY the `status` column (the T11 thread mutator's write
/// path — the first status writer since the 0008-D1/D2 freeze).
/// Legality + the chronicle event are owned by [`super::mutator`];
/// this is the raw column write inside the mutator's transaction
/// (update_thread's raw-UPDATE precedent — no row-count guard: the
/// mutator's validate gate fetched the row first, and the store's
/// single-writer contract makes a concurrent delete unrepresentable).
pub(super) fn set_status(
    store: &Store,
    id: &EntityId,
    status: &ThreadStatus,
) -> Result<(), ThreadError> {
    store.query(
        "UPDATE threads SET status = ? WHERE thread_id = ?",
        &[
            Value::Text(status.as_str().to_string()),
            Value::Text(id.as_str().to_string()),
        ],
    )?;
    Ok(())
}
