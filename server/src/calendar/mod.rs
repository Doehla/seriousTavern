//! The pluggable calendar module (§3.4, docs/game_system.md): a standard
//! handle surface that all calendar-dependent functionality depends on,
//! with concrete calendars as declared implementations of that surface.
//!
//! Library-first module: pure logic, no store, no I/O, no clock, no new
//! dependencies. The five surface capabilities ([`CalendarSurface`]) —
//! structure declaration, date arithmetic, day-rollover detection,
//! formatting/rendering, festival/hook points — are trait methods with
//! structure-derived default implementations, so a concrete calendar is
//! just data. [`standard_7x12`] / [`Standard7x12`] ship as the baseline
//! default; consumers depend on the surface, never the concrete default.
//!
//! Split by concern: errors (named [`CalendarError`], [`CalendarStateError`]),
//! structure (the declaration data model), date (the [`Date`] day-number
//! type and its structure-driven conversions), surface (the trait),
//! standard (the default declaration + implementation), state (task
//! 0006-T7: the store-backed §3.4 side — declarations, play state, day
//! entries — free functions over `&Store`, the rules/dal.rs layout
//! precedent: state access lives IN this module, never a separate DAL
//! type). The pure core stays pure; the §7.1 day-rollover tick is still
//! deferred, consuming the state surface's rollover predicate.

mod date;
mod errors;
mod standard;
mod state;
mod structure;
mod surface;

#[cfg(test)]
mod tests;

pub use date::{Date, Ymd};
pub use errors::{CalendarError, CalendarStateError, StructureFault};
pub use standard::{Standard7x12, standard_7x12};
pub use state::{
    advance_day, dangling_report, declare_calendar, ensure_tables, entries_for_day,
    get_current_day, get_declaration, init_play_state, list_calendars, rollover_happened,
    schedule_event, unschedule_event, validate_manifest_selection,
};
pub use structure::{CalendarStructure, EpochDecl, FestivalDecl, MonthDecl};
pub use surface::{CalendarSurface, DeclaredCalendar};
