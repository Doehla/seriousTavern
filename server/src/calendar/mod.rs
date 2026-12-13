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
//! Split by concern: errors (named [`CalendarError`]), structure (the
//! declaration data model), date (the [`Date`] day-number type and its
//! structure-driven conversions), surface (the trait), standard (the
//! default declaration + implementation). Wiring to the campaign store
//! and the §7.1 day-rollover tick lands in later tasks (T7) — this module
//! stays the pure core they call.

mod date;
mod errors;
mod standard;
mod structure;
mod surface;

#[cfg(test)]
mod tests;

pub use date::{Date, Ymd};
pub use errors::{CalendarError, StructureFault};
pub use standard::{Standard7x12, standard_7x12};
pub use structure::{CalendarStructure, EpochDecl, FestivalDecl, MonthDecl};
pub use surface::CalendarSurface;
