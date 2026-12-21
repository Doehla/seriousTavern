//! The §3.4 formatting surface: player-friendly and in-fiction rendering
//! as free functions over a declared [`CalendarStructure`], the weekday
//! derivation they share, and [`DeclaredCalendar`] — the data-only
//! calendar wrapper. Single-sourced here for the server crate and the MCP
//! crates (task 0015-T0b); the server's `CalendarSurface` trait keeps its
//! own structure-derived default bodies (accepted residual duplication).
//! Deterministic: no locale, no clock.

use super::date::{Date, Ymd};
use super::errors::{CalendarError, StructureFault};
use super::structure::CalendarStructure;

// --- formatting surface --------------------------------------------------------

/// Player-friendly rendering (§3.4): absolute year, declared month
/// name, day number, and weekday name — all from the declaration.
/// Deterministic: no locale, no clock.
///
/// Format: `Year {year}, {month} {day} ({weekday})`.
pub fn format_player(structure: &CalendarStructure, date: Date) -> Result<String, CalendarError> {
    let ymd = Ymd::from_date(date, structure)?;
    let month = &structure.months[ymd.month as usize - 1];
    let weekday = weekday_name(structure, date)?;
    Ok(format!(
        "Year {}, {} {} ({weekday})",
        ymd.year, month.name, ymd.day
    ))
}

/// In-fiction rendering (§3.4): epoch name plus the year counted from
/// the epoch's start, then the same declared month/day/weekday data.
/// Deterministic: no locale, no clock. Requires a declared epoch
/// covering the date (validated structures always have one — the first
/// epoch starts at day 0); otherwise
/// [`CalendarError::InvalidStructure`].
///
/// Format: `{epoch}, Year {year_in_epoch}, {month} {day} ({weekday})`.
pub fn format_in_fiction(
    structure: &CalendarStructure,
    date: Date,
) -> Result<String, CalendarError> {
    let ymd = Ymd::from_date(date, structure)?;
    let month = &structure.months[ymd.month as usize - 1];
    let weekday = weekday_name(structure, date)?;
    let year_length = i64::from(structure.year_length());
    let epoch = structure
        .epochs
        .iter()
        .rfind(|epoch| epoch.start_day <= date.day_number())
        .ok_or(CalendarError::InvalidStructure {
            fault: StructureFault::EpochMisplaced,
        })?;
    // Epochs start on year boundaries (validated), so integer division
    // yields the epoch's own year number exactly.
    let year_in_epoch = date.day_number() / year_length - epoch.start_day / year_length + 1;
    Ok(format!(
        "{}, Year {}, {} {} ({weekday})",
        epoch.name, year_in_epoch, month.name, ymd.day
    ))
}

/// Weekday name for a date, derived from the declaration: weekday index
/// `day_number % week_length` (day 0 is weekday 0 — the calendar's first
/// day). Total: rejects an undeclared week instead of dividing by zero.
fn weekday_name(structure: &CalendarStructure, date: Date) -> Result<&str, CalendarError> {
    if structure.week_length == 0 {
        return Err(CalendarError::InvalidStructure {
            fault: StructureFault::WeekLengthMismatch,
        });
    }
    // `day_number` is non-negative by construction, so the remainder is
    // too and the `as usize` cast is safe.
    let index = (date.day_number() % i64::from(structure.week_length)) as usize;
    structure
        .week_names
        .get(index)
        .map(String::as_str)
        .ok_or(CalendarError::InvalidStructure {
            fault: StructureFault::WeekLengthMismatch,
        })
}

/// Data-only calendar surface bound to a declared
/// [`CalendarStructure`] (§3.4: "declared as data, not hard-coded").
/// The runtime-binding seam: the manifest-chosen calendar module
/// resolves to a stored declaration, and this wrapper makes it a
/// surface consumers can call. Shared-owned since 0015-T0b; the server
/// keeps a separate same-named wrapper (server/src/calendar/surface.rs)
/// that implements the `CalendarSurface` trait over the shared structure
/// type — import with care.
#[derive(Debug, Clone)]
pub struct DeclaredCalendar {
    structure: CalendarStructure,
}

impl DeclaredCalendar {
    /// Bind a surface to a declared structure.
    pub fn new(structure: CalendarStructure) -> Self {
        Self { structure }
    }

    /// Player-friendly rendering (§3.4); see [`format_player`].
    pub fn format_player(&self, date: Date) -> Result<String, CalendarError> {
        format_player(&self.structure, date)
    }

    /// In-fiction rendering (§3.4); see [`format_in_fiction`].
    pub fn format_in_fiction(&self, date: Date) -> Result<String, CalendarError> {
        format_in_fiction(&self.structure, date)
    }
}
