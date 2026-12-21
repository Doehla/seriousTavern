//! Named calendar errors (§3.4): [`CalendarError`] variants for date
//! arithmetic against a [`CalendarStructure`](super::structure::CalendarStructure).
//! Hand-rolled per the minimal-deps house rule (docs/code_rust.md), in the
//! style of [`IdError`](crate::ids::IdError).

use std::fmt;

// --- errors (hand-rolled; minimal-deps house rule, docs/code_rust.md) -----

/// Why a [`CalendarStructure`](super::structure::CalendarStructure)
/// declaration is malformed (§3.4 structure declaration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructureFault {
    /// No months declared — year length would be zero.
    NoMonths,
    /// A declared month has zero length.
    ZeroLengthMonth,
    /// `week_length` is zero or disagrees with the declared week names.
    WeekLengthMismatch,
    /// Epoch list is empty, unordered, does not start at day 0, or starts
    /// mid-year (not on a year boundary).
    EpochMisplaced,
    /// A festival references a month or day outside the declared structure.
    FestivalOutOfRange,
}

impl fmt::Display for StructureFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::NoMonths => "calendar declares no months",
            Self::ZeroLengthMonth => "a declared month has zero length",
            Self::WeekLengthMismatch => "week_length disagrees with week_names",
            Self::EpochMisplaced => "epochs must start at day 0 and on year boundaries",
            Self::FestivalOutOfRange => "festival date falls outside the declared year",
        };
        f.write_str(message)
    }
}

impl std::error::Error for StructureFault {}

/// Every way calendar date arithmetic can fail. Structured variants let
/// callers (and tests) assert on named reasons without string matching;
/// Display messages are deterministic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarError {
    /// Arithmetic addressed a day before the calendar's epoch: day numbers
    /// are non-negative, day 0 being the first day of year 1.
    DayBeforeEpoch { day: i64 },
    /// Day-number arithmetic overflowed `i64` (unreachable at campaign
    /// scale; kept so surface operations stay total, never panicking).
    Overflow { day: i64 },
    /// A (year, month, day) triple falls outside the declared structure
    /// (year < 1, unknown month, or day past the month's declared length).
    OutOfRange { year: i64, month: u32, day: u32 },
    /// The structure declaration is malformed; see the named fault.
    InvalidStructure { fault: StructureFault },
}

impl fmt::Display for CalendarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DayBeforeEpoch { day } => {
                write!(f, "day {day} precedes the calendar epoch (day 0)")
            }
            Self::Overflow { day } => {
                write!(f, "day-number arithmetic from {day} overflows i64")
            }
            Self::OutOfRange { year, month, day } => {
                write!(
                    f,
                    "date year {year}, month {month}, day {day} is out of range"
                )
            }
            Self::InvalidStructure { fault } => write!(f, "invalid calendar structure: {fault}"),
        }
    }
}

impl std::error::Error for CalendarError {}
