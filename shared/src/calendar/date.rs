//! Module-relative date types (§3.4): [`Date`], an absolute day number,
//! and [`Ymd`], its (year, month, day) decomposition. Every conversion is
//! derived from a [`CalendarStructure`] declaration — nothing here knows
//! what a "week" or a "month" is until the structure says so.

use super::errors::CalendarError;
use super::structure::CalendarStructure;

// --- dates -------------------------------------------------------------------

/// An in-game date as an absolute day number (§3.4 date type).
///
/// Day 0 is the first day of year 1, month 1, day 1 of the declared
/// structure; day numbers never go negative (arithmetic before the epoch
/// is [`CalendarError::DayBeforeEpoch`], not a wraparound). The number is
/// the only state: everything else — year, month, day-of-month, weekday,
/// festivals — is derived on demand from the structure declaration.
///
/// Representation choice: `i64` rather than `i32`. Both are far beyond any
/// plausible campaign (`i32` caps near 5.9M days ≈ 16k years at 365-day
/// years), but `i64` matches the common day-count convention (chrono and
/// friends count days/ticks in 64-bit) and removes any overflow debate at
/// no cost on 64-bit targets. Recorded per the ticket; the structure —
/// not the representation — drives all arithmetic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date(i64);

impl Date {
    /// The absolute day number carried by this date.
    pub const fn day_number(self) -> i64 {
        self.0
    }

    /// Build a date from an absolute day number. Day numbers are
    /// non-negative; anything earlier is [`CalendarError::DayBeforeEpoch`]
    /// (the calendar simply starts at day 0 — §3.4 declares no pre-epoch
    /// time).
    pub const fn try_from_day_number(day: i64) -> Result<Self, CalendarError> {
        if day < 0 {
            Err(CalendarError::DayBeforeEpoch { day })
        } else {
            Ok(Self(day))
        }
    }
}

/// A (year, month, day) triple in the calendar's declared structure
/// (§3.4 date arithmetic surface). All fields are 1-based positions in the
/// declaration: year 1 is the calendar's first year, month 1 the first
/// declared month, day 1 the first day of that month. Conversion to and
/// from a [`Date`] is structure-driven — see [`Date`] helpers — and
/// validates against the declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ymd {
    /// 1-based year number (1 = first year of the calendar).
    pub year: i64,
    /// 1-based month index within the year.
    pub month: u32,
    /// 1-based day within the month.
    pub day: u32,
}

impl Ymd {
    /// Compose a [`Date`] from this triple, validating it against the
    /// declared structure (§3.4: arithmetic respects declared
    /// month/week/year lengths). The year length is derived from the
    /// declaration, so irregular month lengths need no special cases.
    pub fn to_date(self, structure: &CalendarStructure) -> Result<Date, CalendarError> {
        if self.year < 1 {
            return Err(CalendarError::OutOfRange {
                year: self.year,
                month: self.month,
                day: self.day,
            });
        }
        let month = self
            .month
            .checked_sub(1)
            .and_then(|index| structure.months.get(index as usize));
        let month = month.ok_or(CalendarError::OutOfRange {
            year: self.year,
            month: self.month,
            day: self.day,
        })?;
        if self.day < 1 || self.day > month.length {
            return Err(CalendarError::OutOfRange {
                year: self.year,
                month: self.month,
                day: self.day,
            });
        }
        let year_length = i64::from(structure.year_length());
        // Checked arithmetic keeps this fallible function total, matching
        // the module's no-panic policy (errors.rs `Overflow` docs). On the
        // year-multiply overflow the payload carries the offending year —
        // the only single-operand context available at that point; later
        // overflows carry the partial day number.
        let mut day_number = (self.year - 1)
            .checked_mul(year_length)
            .ok_or(CalendarError::Overflow { day: self.year })?;
        for declared in structure.months.iter().take(self.month as usize - 1) {
            day_number = day_number
                .checked_add(i64::from(declared.length))
                .ok_or(CalendarError::Overflow { day: day_number })?;
        }
        day_number = day_number
            .checked_add(i64::from(self.day) - 1)
            .ok_or(CalendarError::Overflow { day: day_number })?;
        Date::try_from_day_number(day_number)
    }

    /// Decompose a [`Date`] into this triple against the declared
    /// structure (§3.4). Total for any valid date and any structurally
    /// sound declaration: the year length is derived from the declared
    /// month lengths, and the month walk is bounded by that sum.
    pub fn from_date(date: Date, structure: &CalendarStructure) -> Result<Self, CalendarError> {
        let year_length = structure.year_length();
        if year_length == 0 {
            // Defensive: `validate` rejects month-less declarations before
            // they reach arithmetic; this keeps decompose panic-free for
            // hand-built structs too.
            return Err(CalendarError::InvalidStructure {
                fault: super::errors::StructureFault::NoMonths,
            });
        }
        let year_length = i64::from(year_length);
        let day = date.day_number();
        let year_index = day / year_length;
        let mut day_of_year = day % year_length;
        for (index, month) in structure.months.iter().enumerate() {
            let length = i64::from(month.length);
            if day_of_year < length {
                return Ok(Self {
                    year: year_index + 1,
                    month: index as u32 + 1,
                    day: day_of_year as u32 + 1,
                });
            }
            day_of_year -= length;
        }
        // Unreachable for a non-empty declaration (the year length is the
        // sum of the month lengths, so some month always absorbs the
        // remainder); kept total rather than panicking.
        Err(CalendarError::OutOfRange {
            year: year_index + 1,
            month: 0,
            day: 0,
        })
    }
}
