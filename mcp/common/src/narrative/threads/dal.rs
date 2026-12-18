//! The threads DAL (§5.2, task 0008-T2): DDL, CRUD surface,
//! visibility-filtered reads, retirement, the derived deadline-status
//! view, and the two-pass load-time dangling report. Free functions
//! over `&ReadOnlyStore` (arcs/dal.rs style) — this module owns ALL thread
//! SQL; the store layer only calls [`ensure_tables`] for lifecycle
//! convergence.
//!
//! Status and `clock_size` are FROZEN at creation (0008-D1/D2):
//! [`update_thread`] has no status/clock_size parameter — status
//! changes are §9 chronicle events, and the W-tool mutator pipeline is
//! deferred; the typed columns are the seam for that future work.
//! Retirement is a hard delete + tombstone (characters precedent).

use crate::shared::calendar_core::Date;
use crate::shared::ids::EntityId;
use crate::shared::visibility::Visibility;
use crate::store::ReadOnlyStore;
use doltlite::{Row, Value};

use super::error::ThreadError;
use super::types::{DeadlineStatus, ObjectiveCondition, Thread, ThreadDeadline, ThreadStatus};

/// Column list shared by every SELECT (row indices are positional —
/// must match the DDL column order).
const SELECT_COLUMNS: &str = "thread_id, status, objective, giver, participants, clock_size, deadline_event, scheduled_day, window_start, window_end, visibility";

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
pub(super) fn fetch_raw(
    store: &ReadOnlyStore,
    id: &EntityId,
) -> Result<Option<Thread>, ThreadError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM threads WHERE thread_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    Ok(Some(parse_thread_row(row)?))
}

// --- read surface ----------------------------------------------------------------

/// Fetch one thread by id (§5.2). `audience` `None` = GM view (no
/// filtering); `Some(audience)` hides `gm`-tagged threads
/// ([`Visibility::visible_to_audience`]; arcs `get_arc` precedent —
/// the layer FILTERS, never deletes). Absent id = `Ok(None)`.
pub fn get_thread(
    store: &ReadOnlyStore,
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
    store: &ReadOnlyStore,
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
    store: &ReadOnlyStore,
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
