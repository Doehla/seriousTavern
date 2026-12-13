//! Calendar structure declaration (§3.4): the data model every calendar
//! implementation declares — epochs, weeks, months, year length, day label,
//! and festival/hook points. Pure data + validation; no arithmetic here
//! (that lives in [`date`](super::date) and the [`CalendarSurface`]
//! implementation).

use super::errors::{CalendarError, StructureFault};
use serde::{Deserialize, Serialize};

// --- declarations -----------------------------------------------------------

/// One epoch of the timeline (§3.4: "epochs, weeks, months, years, day
/// length; declared as data"). An epoch is a naming band over the absolute
/// day line, not a separate arithmetic space: date arithmetic is epoch-
/// independent, and epochs only affect in-fiction rendering (name + the
/// year number counted from the epoch's start).
///
/// Declaration rules (enforced by
/// [`CalendarStructure::validate`](super::structure::CalendarStructure::validate)):
/// epochs are listed in increasing `start_day` order, the first starts at
/// absolute day 0, and every `start_day` is a multiple of the year length,
/// so epoch boundaries always fall on year boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpochDecl {
    /// In-fiction epoch name, e.g. `"Dawn Age"`.
    pub name: String,
    /// Absolute day number on which this epoch begins; must be a multiple
    /// of the declared year length (0 for the first epoch).
    pub start_day: i64,
}

/// One month of the declared year (§3.4 structure declaration). Month
/// lengths are declared individually, which covers both regular years
/// (equal lengths) and irregular ones (a trailing festival month, a
/// leap-style intercalation, …) with no special cases in code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonthDecl {
    /// Month name as rendered by both formatting modes, e.g. `"Fairmoon"`.
    pub name: String,
    /// Length of the month in days; must be ≥ 1.
    pub length: u32,
}

/// A declared festival/hook point (§3.4): a named date other systems
/// anchor to (events §3.5). Festivals recur every year at the declared
/// (month, day) position; they are pure declaration data — the surface
/// only enumerates them, it never schedules anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FestivalDecl {
    /// Festival name, e.g. `"Harvest Fair"`.
    pub name: String,
    /// 1-based month index within the year (1 = first declared month).
    pub month: u32,
    /// 1-based day within that month.
    pub day: u32,
}

/// The §3.4 structure declaration: everything a calendar implementation
/// knows about its own cycles, as data. All arithmetic, formatting, and
/// festival enumeration in this module derive from these fields — no
/// cycle length is ever hard-coded (the default 7×12 is just one
/// declaration of this type, see
/// [`standard_7x12`](super::standard::standard_7x12)).
///
/// Conventions:
/// - `week_names.len()` must equal `week_length`; index `i` is the name of
///   weekday `i`, where weekday 0 is the first day of the calendar
///   (absolute day 0).
/// - The year is the concatenation of `months` in declaration order; the
///   year length is derived (sum of month lengths), never stored twice.
/// - `day_label` names one day in the calendar's own voice (e.g. `"day"`);
///   it is declaration data carried through for future duration rendering.
///
/// Construction: fill the fields directly, then call
/// [`validate`](Self::validate) before use. Declarations built in code
/// (the baseline) validate once at construction; declarations loaded from
/// records validate at load time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarStructure {
    /// Calendar name as declared, e.g. `"Standard 7x12"`.
    pub name: String,
    /// Epoch naming bands, in increasing `start_day` order (see
    /// [`EpochDecl`]).
    pub epochs: Vec<EpochDecl>,
    /// Number of days in a week (§3.4); must be ≥ 1 and match
    /// `week_names.len()`.
    pub week_length: u32,
    /// Weekday names, one per `week_length` slot (see [`CalendarStructure`]
    /// for indexing).
    pub week_names: Vec<String>,
    /// Months of the year in calendar order; together they define the year.
    pub months: Vec<MonthDecl>,
    /// Name for a single day in the calendar's voice (e.g. `"day"`).
    pub day_label: String,
    /// Declared festival/hook points (§3.4), any order.
    pub festivals: Vec<FestivalDecl>,
}

impl CalendarStructure {
    /// Total days in one year — derived from the declared month lengths
    /// (§3.4: year length follows the declaration, never hard-coded).
    ///
    /// # Panics
    /// Panics if the declaration has no months (invalid; caught by
    /// [`validate`](Self::validate) before any arithmetic runs).
    pub fn year_length(&self) -> u32 {
        self.months.iter().map(|m| m.length).sum()
    }

    /// Full declaration validation (§3.4): months exist and are non-empty,
    /// week length matches the week names, epochs are ordered, start at
    /// day 0, and fall on year boundaries, and every festival lands inside
    /// the declared year. Returns the first fault found, if any.
    pub fn validate(&self) -> Result<(), CalendarError> {
        if self.months.is_empty() {
            return Err(invalid(StructureFault::NoMonths));
        }
        if self.months.iter().any(|m| m.length == 0) {
            return Err(invalid(StructureFault::ZeroLengthMonth));
        }
        if self.week_length == 0 || self.week_length as usize != self.week_names.len() {
            return Err(invalid(StructureFault::WeekLengthMismatch));
        }
        let year = self.year_length() as i64;
        let mut previous = None;
        for epoch in &self.epochs {
            if epoch.start_day < 0 || epoch.start_day % year != 0 {
                return Err(invalid(StructureFault::EpochMisplaced));
            }
            if let Some(previous) = previous
                && epoch.start_day <= previous
            {
                return Err(invalid(StructureFault::EpochMisplaced));
            }
            previous = Some(epoch.start_day);
        }
        if self.epochs.first().map(|e| e.start_day) != Some(0) {
            return Err(invalid(StructureFault::EpochMisplaced));
        }
        for festival in &self.festivals {
            // A festival is valid only if its month exists (1-based) and its
            // day lands inside that month. `is_some_and` folds both the
            // missing-month case (None ⇒ false) and the out-of-range-day case
            // (Some(false)) into a single reject.
            let in_range = festival
                .month
                .checked_sub(1)
                .and_then(|index| self.months.get(index as usize))
                .is_some_and(|m| festival.day >= 1 && festival.day <= m.length);
            if !in_range {
                return Err(invalid(StructureFault::FestivalOutOfRange));
            }
        }
        Ok(())
    }
}

fn invalid(fault: StructureFault) -> CalendarError {
    CalendarError::InvalidStructure { fault }
}
