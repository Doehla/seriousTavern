//! Event read surface (§3.5/§3.6): the event record types are
//! re-exported from the shared crate (task 0015-T0b) —
//! `serious-tavern-shared` is the single source. This shim keeps every
//! `crate::shared::events::...` path stable (0011 self-containedness: mcp
//! still never depends on the server crate). Leftovers below (named
//! entanglement, 0011 read-side split): the crate-local error enum, the
//! doltlite row parsers, and the two read queries the calendar MCP's
//! `event_schedule_inspect` needs. Write paths (create/update/delete/
//! dangling report) stay server-side; MCP only ever reads.

use doltlite::{Row, Value};

use super::calendar_core::Date;
use super::ids::EntityId;
use super::visibility::Visibility;
use crate::store::StoreError;

pub use serious_tavern_shared::events::{EventRecord, EventStatus, ResourceReq};

// --- errors ----------------------------------------------------------------

/// Event-layer failures reachable on the read surface (the server's full
/// enum covers write paths too; Display strings for these variants are
/// byte-identical).
#[derive(Debug)]
pub enum EventError {
    /// The store layer failed.
    Store(StoreError),
    /// An id text (from stored data) failed [`EntityId::parse`].
    MalformedId { raw: String },
    /// An event id's domain segment is not `event` (§1.2/§3.5).
    BadDomain { raw: String },
    /// A resource requirement carried a zero quantity (§3.6: quantities
    /// are ≥ 1 when present).
    BadQty { raw: String },
    /// A stored day number failed [`Date::try_from_day_number`] (a
    /// negative day is a corrupt row — §3.4 day numbers never go
    /// negative).
    BadDate { raw: String },
    /// A stored JSON cell (prereqs/resource_reqs) did not parse (§3.6
    /// body contract).
    InvalidBody { raw: String },
}

impl std::fmt::Display for EventError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::MalformedId { raw } => write!(f, "malformed event id `{raw}`"),
            Self::BadDomain { raw } => {
                write!(f, "event id `{raw}`: domain segment must be `event`")
            }
            Self::BadQty { raw } => {
                write!(
                    f,
                    "resource requirement `{raw}`: quantity must be at least 1"
                )
            }
            Self::BadDate { raw } => write!(f, "event date `{raw}`: day numbers are non-negative"),
            Self::InvalidBody { raw } => write!(f, "invalid event JSON body `{raw}`"),
        }
    }
}

impl std::error::Error for EventError {}

impl From<StoreError> for EventError {
    fn from(e: StoreError) -> Self {
        EventError::Store(e)
    }
}

// --- row parsing (strict; corrupt rows refuse loudly) ---------------------------

/// Column order fixed for every SELECT over `events` (row parsers depend
/// on it; chronicle SELECT_COLUMNS precedent).
const SELECT_COLUMNS: &str = "event_id, scope_anchor, scheduled_date, \
     window_start, window_end, player_agreed, undecided, world_event, \
     visibility, prereqs, resource_reqs";

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, rules row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, EventError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            EventError::Store(StoreError::Sql(format!(
                "event row missing `{column}` cell"
            )))
        })
}

/// Integer cell at `idx` (day numbers, flags); same corruption contract.
fn int(row: &Row, idx: usize, column: &str) -> Result<i64, EventError> {
    row.get(idx).and_then(|v| v.as_i64()).ok_or_else(|| {
        EventError::Store(StoreError::Sql(format!(
            "event row missing `{column}` cell"
        )))
    })
}

/// Integer-or-NULL cell at `idx` (window bounds; scope opt_text pattern —
/// `Some(Value::Null)` and `None` are both NULL).
fn opt_int(row: &Row, idx: usize, column: &str) -> Result<Option<i64>, EventError> {
    match row.get(idx) {
        Some(Value::Integer(n)) => Ok(Some(*n)),
        Some(Value::Null) | None => Ok(None),
        _ => Err(EventError::Store(StoreError::Sql(format!(
            "event row: `{column}` must be an integer or NULL"
        )))),
    }
}

/// Parse a stored id cell; unparseable = corrupt data (named
/// [`EventError::MalformedId`] carrying the raw string).
fn parse_id(raw: &str) -> Result<EntityId, EventError> {
    EntityId::parse(raw).map_err(|_| EventError::MalformedId {
        raw: raw.to_string(),
    })
}

/// Parse a stored event id: grammar + `event` domain (§3.5; the kind
/// segment is free — baseline kind registration is T8/T9).
fn parse_event_id(raw: &str) -> Result<EntityId, EventError> {
    let id = parse_id(raw)?;
    if id.domain() != "event" {
        return Err(EventError::BadDomain {
            raw: raw.to_string(),
        });
    }
    Ok(id)
}

/// Parse a stored JSON cell (prereqs/resource_reqs); unparseable =
/// corrupt data (named [`EventError::InvalidBody`]).
fn parse_json(raw: &str) -> Result<serde_json::Value, EventError> {
    serde_json::from_str(raw).map_err(|_| EventError::InvalidBody {
        raw: raw.to_string(),
    })
}

/// Parse a stored prereqs cell: a JSON array of id strings (§3.6 stable
/// ids, never positional).
fn parse_refs(raw: &str) -> Result<Vec<EntityId>, EventError> {
    let value = parse_json(raw)?;
    let mut ids = Vec::new();
    for item in value.as_array().ok_or_else(|| EventError::InvalidBody {
        raw: raw.to_string(),
    })? {
        let text = item.as_str().ok_or_else(|| EventError::InvalidBody {
            raw: raw.to_string(),
        })?;
        ids.push(parse_id(text)?);
    }
    Ok(ids)
}

/// Parse a stored resource_reqs cell: a JSON array of objects
/// `{"id": "<stable id>"[, "qty": <int ≥ 1>]}` (§3.6).
fn parse_resource_reqs(raw: &str) -> Result<Vec<ResourceReq>, EventError> {
    let value = parse_json(raw)?;
    let mut reqs = Vec::new();
    for item in value.as_array().ok_or_else(|| EventError::InvalidBody {
        raw: raw.to_string(),
    })? {
        let id_text = item
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| EventError::InvalidBody {
                raw: raw.to_string(),
            })?;
        let id = parse_id(id_text)?;
        let qty = match item.get("qty") {
            None | Some(serde_json::Value::Null) => None,
            Some(q) => {
                let n = q.as_u64().ok_or_else(|| EventError::BadQty {
                    raw: item.to_string(),
                })?;
                let qty = u32::try_from(n).map_err(|_| EventError::BadQty {
                    raw: item.to_string(),
                })?;
                if qty < 1 {
                    return Err(EventError::BadQty {
                        raw: item.to_string(),
                    });
                }
                Some(qty)
            }
        };
        reqs.push(ResourceReq { id, qty });
    }
    Ok(reqs)
}

/// Parse a stored day number (§3.4): non-negative i64 → [`Date`];
/// negative = corrupt row (named [`EventError::BadDate`]).
fn parse_day(raw: i64) -> Result<Date, EventError> {
    Date::try_from_day_number(raw).map_err(|_| EventError::BadDate {
        raw: raw.to_string(),
    })
}

/// Parse a stored 0/1 flag cell (§3.5 booleans stored as INTEGER).
fn parse_flag(raw: i64, column: &str) -> Result<bool, EventError> {
    match raw {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(EventError::Store(StoreError::Sql(format!(
            "event row: `{column}` must be 0 or 1, got {other}"
        )))),
    }
}

/// Parse a stored visibility cell (§1.6): bare lowercase TEXT; unknown =
/// corrupt row (chronicle OQ-6 strictness precedent — the shared parse is
/// Option-only; the event layer owns strictness via the Sql channel).
fn parse_visibility(raw: &str) -> Result<Visibility, EventError> {
    Visibility::parse(raw).ok_or_else(|| {
        EventError::Store(StoreError::Sql(format!(
            "event row carries unknown visibility `{raw}`"
        )))
    })
}

/// Parse an `events` row (column order fixed by [`SELECT_COLUMNS`]).
fn parse_event_row(row: Row) -> Result<EventRecord, EventError> {
    let window_start = opt_int(&row, 3, "window_start")?
        .map(parse_day)
        .transpose()?;
    let window_end = opt_int(&row, 4, "window_end")?.map(parse_day).transpose()?;
    Ok(EventRecord {
        event_id: parse_event_id(&text(&row, 0, "event_id")?)?,
        scope_anchor: parse_id(&text(&row, 1, "scope_anchor")?)?,
        scheduled_date: parse_day(int(&row, 2, "scheduled_date")?)?,
        window_start,
        window_end,
        player_agreed: parse_flag(int(&row, 5, "player_agreed")?, "player_agreed")?,
        undecided: parse_flag(int(&row, 6, "undecided")?, "undecided")?,
        world_event: parse_flag(int(&row, 7, "world_event")?, "world_event")?,
        visibility: parse_visibility(&text(&row, 8, "visibility")?)?,
        prereqs: parse_refs(&text(&row, 9, "prereqs")?)?,
        resource_reqs: parse_resource_reqs(&text(&row, 10, "resource_reqs")?)?,
    })
}

// --- read surface ---------------------------------------------------------------

/// Fetch one event by id; `Ok(None)` = absent (get-or-null contract,
/// scope get precedent).
pub fn get_event(
    store: &crate::store::ReadOnlyStore,
    event_id: &EntityId,
) -> Result<Option<EventRecord>, EventError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM events WHERE event_id = ?"),
        &[Value::Text(event_id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_event_row).transpose()
}

/// List events with a target date inside `[start, end]` (inclusive both
/// ends — §3.6 scheduling query), ordered by `(scheduled_date,
/// event_id)` for determinism.
pub fn list_events_scheduled_between(
    store: &crate::store::ReadOnlyStore,
    start: Date,
    end: Date,
) -> Result<Vec<EventRecord>, EventError> {
    if start.day_number() > end.day_number() {
        return Ok(Vec::new());
    }
    let rows = store.query(
        &format!(
            "SELECT {SELECT_COLUMNS} FROM events \
             WHERE scheduled_date BETWEEN ? AND ? \
             ORDER BY scheduled_date, event_id"
        ),
        &[
            Value::Integer(start.day_number()),
            Value::Integer(end.day_number()),
        ],
    )?;
    rows.into_iter().map(parse_event_row).collect()
}
