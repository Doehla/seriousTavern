//! The §3.4 calendar pure core: the [`Date`]/[`Ymd`] day-number types,
//! the structure declaration data model ([`CalendarStructure`] + the decl
//! types, with the inherent `year_length`/`validate`), the named errors
//! ([`CalendarError`], [`StructureFault`]), and the formatting surface
//! ([`format_player`], [`format_in_fiction`], [`DeclaredCalendar`]) —
//! single-sourced here for the server crate and the MCP crates
//! (task 0015-T0b). Pure logic only: no store, no I/O, no clock, no new
//! dependencies. Storage-backed state (declared calendars, play state,
//! day entries) and the server's `CalendarSurface` trait stay in the
//! consuming crates.

mod date;
mod errors;
mod structure;
mod surface;

#[cfg(test)]
mod tests;

pub use date::{Date, Ymd};
pub use errors::{CalendarError, StructureFault};
pub use structure::{CalendarStructure, EpochDecl, FestivalDecl, MonthDecl};
pub use surface::{DeclaredCalendar, format_in_fiction, format_player};
