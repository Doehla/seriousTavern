//! `calendar` MCP — fetch tools for the in-game calendar and events
//! (game_system.md §3.4–§3.6, §8.3 "Calendar & events").
//!
//! Fetch tools (READ/QUERY class only):
//!
//! - `calendar_read_date` — current in-game date, formatted per the
//!   calendar module's handle surface (§3.4).
//! - `event_list_for_day` — chronicle events for any day/scope via the
//!   `(day, scope, type)` index (§3.5).
//! - `event_history_query` — cross-day history queries ("what happened
//!   on day N in scope S", "events of type T this week") (§3.5).
//! - `event_schedule_inspect` — planned events with scheduling fields,
//!   prerequisites, resource requirements (§3.6).
//!
//! NOT here: `event_create`, `event_set_flags`, `event_reschedule` —
//! W (propose-write) tools whose `request -> validate -> apply` path
//! runs through the §9 pipeline at the end of the loop, not MCP.
//!
//! Query path: [`query`] dispatches a tool name to a pure store query
//! over the §3 state (calendar declarations/play state, chronicle,
//! events) through the read-only store view. Args and results are JSON;
//! errors are named ([`McpError`](crate::McpError)). The catalog
//! ([`fetch_tools`](crate::FetchTool)) stays metadata — the transport
//! lists it and dispatches through this module.

use serde_json::{Value, json};

use crate::shared::calendar_core::{Date, DeclaredCalendar, get_current_day, get_declaration};
use crate::shared::chronicle::{self, RecordFilter, provenance_to_text};
use crate::shared::events::{self, EventRecord};
use crate::shared::ids::{ENTITY_ID_PATTERN, EntityId};
use crate::shared::manifest::manifest_get;
use crate::shared::steer;
use crate::shared::visibility::Visibility;
use crate::store::ReadOnlyStore;
use crate::{FetchTool, McpError};

/// Fetch tools the `calendar` MCP exposes.
///
/// Names and purposes mirror the §8.3 catalog.
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![
        FetchTool {
            name: "calendar_read_date",
            summary: "current in-game date, formatted per the calendar \
                      module's handle surface (§3.4)",
            description: "current in-game date, formatted per the calendar \
                          module's handle surface (§3.4)",
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
        },
        FetchTool {
            name: "event_list_for_day",
            summary: "chronicle events for any day/scope via the \
                      (day, scope, type) index (§3.5)",
            description: "chronicle events for any day/scope via the \
                          (day, scope, type) index (§3.5)",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "day": { "type": "integer" },
                    "scope": { "type": "string" },
                    "rtype": { "type": "string" },
                    "visibility": { "type": "string", "enum": ["gm", "player"] },
                    "limit": { "type": "integer", "minimum": 0 },
                },
                "required": ["day"],
                "additionalProperties": false,
            }),
        },
        FetchTool {
            name: "event_history_query",
            summary: "cross-day history queries (§3.5)",
            description: "cross-day history queries (§3.5)",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "from_day": { "type": "integer" },
                    "to_day": { "type": "integer" },
                    "scope": { "type": "string" },
                    "rtype": { "type": "string" },
                    "visibility": { "type": "string", "enum": ["gm", "player"] },
                    "limit": { "type": "integer", "minimum": 0 },
                },
                // from_day > to_day is mcp_common InvalidArgs — not
                // duplicated here (the schema cannot order two fields).
                "required": ["from_day", "to_day"],
                "additionalProperties": false,
            }),
        },
        FetchTool {
            name: "event_schedule_inspect",
            summary: "planned events with scheduling fields, \
                      prerequisites, resource requirements (§3.6)",
            description: "planned events with scheduling fields, \
                          prerequisites, resource requirements (§3.6) — \
                          provide event_id (a §1.2 id, domain.kind.slug) \
                          or a full day range (from_day + to_day); the \
                          day-range mode lists planned events, so it is \
                          also the way to discover event ids.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    // §1.2 id grammar (EntityId::parse at runtime —
                    // schedule_inspect); pattern mirrors it.
                    "event_id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                    "from_day": { "type": "integer" },
                    "to_day": { "type": "integer" },
                    "scope": { "type": "string" },
                },
                // XOR (event_id vs. full day range) lives in the tool
                // description; mcp_common enforces it at query time.
                "additionalProperties": false,
            }),
        },
    ]
}

// --- dispatch ----------------------------------------------------------------------

/// Query dispatch (§8.3): tool name → pure store query → JSON result.
/// Unknown names are a named error; the W-class tools live in the §9
/// pipeline, never here.
pub fn query(tool: &str, store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    match tool {
        "calendar_read_date" => read_date(store, args),
        "event_list_for_day" => list_for_day(store, args),
        "event_history_query" => history_query(store, args),
        "event_schedule_inspect" => schedule_inspect(store, args),
        other => Err(McpError::UnknownTool {
            name: other.to_string(),
        }),
    }
}

// --- tools ---------------------------------------------------------------------------

/// `calendar_read_date`: the current in-game date, formatted through the
/// SELECTED calendar module's handle surface (§3.4). Both player-facing
/// and in-fiction renderings are returned (§3.4 surface exposes both);
/// no args.
fn read_date(store: &ReadOnlyStore, _args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "calendar_read_date";
    let query_err = |message: String| McpError::Query {
        tool: TOOL,
        message,
    };
    let selected = manifest_get(store, "selections.calendar_module")
        .map_err(|e| query_err(e.to_string()))?
        .ok_or_else(|| query_err("no calendar module selected".to_string()))?;
    let cal_id = EntityId::parse(&selected)
        .map_err(|e| query_err(format!("stored calendar module id invalid: {e}")))?;
    let structure = get_declaration(store, &cal_id)
        .map_err(|e| query_err(e.to_string()))?
        .ok_or_else(|| query_err(format!("calendar {cal_id} not declared")))?;
    let day = get_current_day(store)
        .map_err(|e| query_err(e.to_string()))?
        .ok_or_else(|| query_err("no current in-game date (init play state first)".to_string()))?;
    let date = Date::try_from_day_number(day)
        .map_err(|e| query_err(format!("current day {day} out of range: {e}")))?;
    let cal = DeclaredCalendar::new(structure);
    Ok(json!({
        "day": day,
        "player": cal.format_player(date).map_err(|e| query_err(e.to_string()))?,
        "in_fiction": cal.format_in_fiction(date).map_err(|e| query_err(e.to_string()))?,
    }))
}

/// `event_list_for_day`: chronicle records for one day, optionally
/// narrowed by scope/type and capped by an audience ceiling (§1.6),
/// recalled over the `(day, scope, type)` index (§3.5).
fn list_for_day(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "event_list_for_day";
    let filter = RecordFilter {
        day: Some(require_i64(args, "day", TOOL)?),
        day_range: None,
        scope: opt_str(args, "scope", TOOL)?,
        rtype: opt_str(args, "rtype", TOOL)?,
        visibility: opt_visibility(args, "visibility", TOOL)?,
    };
    let limit = opt_limit(args, TOOL)?;
    let records = chronicle::query(store, &filter, limit).map_err(|e| McpError::Query {
        tool: TOOL,
        message: e.to_string(),
    })?;
    Ok(Value::Array(records.iter().map(record_json).collect()))
}

/// `event_history_query`: cross-day history over an inclusive day range
/// ("what happened on day N in scope S" = `from_day == to_day`; "events
/// of type T this week" = range + `rtype`), same filters as
/// [`list_for_day`] (§3.5).
fn history_query(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "event_history_query";
    let from = require_i64(args, "from_day", TOOL)?;
    let to = require_i64(args, "to_day", TOOL)?;
    if from > to {
        return Err(McpError::InvalidArgs {
            tool: TOOL,
            message: format!("from_day ({from}) > to_day ({to})"),
        });
    }
    let filter = RecordFilter {
        day: None,
        day_range: Some((from, to)),
        scope: opt_str(args, "scope", TOOL)?,
        rtype: opt_str(args, "rtype", TOOL)?,
        visibility: opt_visibility(args, "visibility", TOOL)?,
    };
    let limit = opt_limit(args, TOOL)?;
    let records = chronicle::query(store, &filter, limit).map_err(|e| McpError::Query {
        tool: TOOL,
        message: e.to_string(),
    })?;
    Ok(Value::Array(records.iter().map(record_json).collect()))
}

/// `event_schedule_inspect`: PLANNED events (§3.6) from the events
/// table — by `event_id`, or by an inclusive scheduled-day range with
/// an optional scope filter (client-side: the events table is
/// story-scale; an index-friendly range+scope query is deferred until
/// scale demands it).
fn schedule_inspect(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "event_schedule_inspect";
    let query_err = |message: String| McpError::Query {
        tool: TOOL,
        message,
    };
    // Present-but-wrong-typed `event_id` is named as such — it must not
    // silently fall through to the range path.
    let event_id_arg = match args.get("event_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| McpError::InvalidArgs {
            tool: TOOL,
            message: "'event_id' must be a string".to_string(),
        })?),
    };
    if let Some(raw_id) = event_id_arg {
        let event_id = steer::invalid_id(TOOL, "event_id", raw_id)?;
        return match events::get_event(store, &event_id).map_err(|e| query_err(e.to_string()))? {
            Some(record) => Ok(json!([event_json(&record)])),
            None => Err(steer::not_found(
                TOOL,
                "event_id",
                format!("event {raw_id} not found"),
            )),
        };
    }
    // No id: a full day range is required (actionable when nothing given).
    if args.get("from_day").is_none() && args.get("to_day").is_none() {
        return Err(McpError::InvalidArgs {
            tool: TOOL,
            message: "provide event_id or a full day range".to_string(),
        });
    }
    let from = require_i64(args, "from_day", TOOL)?;
    let to = require_i64(args, "to_day", TOOL)?;
    if from > to {
        return Err(McpError::InvalidArgs {
            tool: TOOL,
            message: format!("from_day ({from}) > to_day ({to})"),
        });
    }
    let start = Date::try_from_day_number(from).map_err(|e| McpError::InvalidArgs {
        tool: TOOL,
        message: format!("from_day: {e}"),
    })?;
    let end = Date::try_from_day_number(to).map_err(|e| McpError::InvalidArgs {
        tool: TOOL,
        message: format!("to_day: {e}"),
    })?;
    let events = events::list_events_scheduled_between(store, start, end)
        .map_err(|e| query_err(e.to_string()))?;
    let scope = opt_str(args, "scope", TOOL)?;
    let selected: Vec<&EventRecord> = events
        .iter()
        .filter(|e| {
            scope
                .as_deref()
                .is_none_or(|s| e.scope_anchor.as_str() == s)
        })
        .collect();
    Ok(Value::Array(
        selected.iter().map(|e| event_json(e)).collect(),
    ))
}

// --- arg parsing ---------------------------------------------------------------------

fn require_i64(args: &Value, field: &str, tool: &'static str) -> Result<i64, McpError> {
    args.get(field)
        .and_then(|v| v.as_i64())
        .ok_or_else(|| McpError::InvalidArgs {
            tool,
            message: format!("missing or non-integer '{field}'"),
        })
}

fn opt_str(args: &Value, field: &str, tool: &'static str) -> Result<Option<String>, McpError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => Err(McpError::InvalidArgs {
            tool,
            message: format!("'{field}' must be a string"),
        }),
    }
}

/// Audience ceiling (§1.6, via [`RecordFilter`]): `player` sees
/// player-facing records; `gm` sees everything.
fn opt_visibility(
    args: &Value,
    field: &str,
    tool: &'static str,
) -> Result<Option<Visibility>, McpError> {
    match opt_str(args, field, tool)? {
        None => Ok(None),
        Some(raw) => Visibility::parse(&raw)
            .ok_or_else(|| McpError::InvalidArgs {
                tool,
                message: format!("'{field}': unknown visibility '{raw}' (expected gm or player)"),
            })
            .map(Some),
    }
}

fn opt_limit(args: &Value, tool: &'static str) -> Result<Option<usize>, McpError> {
    match args.get("limit") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_u64() {
            // try_from, not `as`: the cast is lossless only on 64-bit;
            // overflow is a named invalid-args error everywhere.
            Some(n) => usize::try_from(n)
                .map(Some)
                .map_err(|_| McpError::InvalidArgs {
                    tool,
                    message: "'limit' must be a non-negative integer".to_string(),
                }),
            None => Err(McpError::InvalidArgs {
                tool,
                message: "'limit' must be a non-negative integer".to_string(),
            }),
        },
    }
}

// --- JSON shapes -------------------------------------------------------------------------

/// One chronicle record as JSON (§1.5 fields; payload passes through).
fn record_json(record: &chronicle::ChronicleRecord) -> Value {
    json!({
        "pass_id": record.pass_id,
        "step_seq": record.step_seq,
        "day": record.day,
        "scope": record.scope,
        "rtype": record.rtype,
        "payload": record.payload,
        "visibility": record.visibility.as_text(),
        "provenance": provenance_to_text(record.provenance),
    })
}

/// One planned event as JSON (§3.5/§3.6 fields; dates as day numbers).
fn event_json(event: &EventRecord) -> Value {
    json!({
        "event_id": event.event_id.as_str(),
        "scope_anchor": event.scope_anchor.as_str(),
        "scheduled_day": event.scheduled_date.day_number(),
        "window_start": event.window_start.map(|d| d.day_number()),
        "window_end": event.window_end.map(|d| d.day_number()),
        "player_agreed": event.player_agreed,
        "undecided": event.undecided,
        "world_event": event.world_event,
        "visibility": event.visibility.as_text(),
        "prereqs": event
            .prereqs
            .iter()
            .map(|p| p.as_str().to_string())
            .collect::<Vec<_>>(),
        "resource_reqs": event
            .resource_reqs
            .iter()
            .map(|rq| json!({ "id": rq.id.as_str(), "qty": rq.qty }))
            .collect::<Vec<_>>(),
    })
}
