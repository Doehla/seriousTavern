//! `calendar` MCP — fetch tools for the in-game calendar and events
//! (game_system.md §3.4–§3.6, §8.3 "Calendar & events").
//!
//! Planned fetch tools (READ/QUERY class only):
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
//! No implementation yet: calendar/event state does not exist in code
//! yet (§3.4–§3.6 are design-complete, unimplemented).

use super::FetchTool;

/// Fetch tools the `calendar` MCP will expose once calendar state
/// exists.
///
/// Names and purposes mirror the §8.3 catalog; structure only.
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![
        FetchTool {
            name: "calendar_read_date",
            summary: "current in-game date, formatted per the calendar \
                      module's handle surface (§3.4)",
        },
        FetchTool {
            name: "event_list_for_day",
            summary: "chronicle events for any day/scope via the \
                      (day, scope, type) index (§3.5)",
        },
        FetchTool {
            name: "event_history_query",
            summary: "cross-day history queries (§3.5)",
        },
        FetchTool {
            name: "event_schedule_inspect",
            summary: "planned events with scheduling fields, \
                      prerequisites, resource requirements (§3.6)",
        },
    ]
}
