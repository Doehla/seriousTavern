//! Calendar core read surface (§3.4) — the read-side duplication of the
//! server's `calendar` module (0011-T2): the date type, the structure
//! declaration, the formatting surface, and the two state reads the
//! calendar MCP tools need. Write paths (declare/advance/rollover) stay
//! server-side; MCP only ever reads. Message-construction sites are
//! byte-identical to the server's.

use serde::{Deserialize, Serialize};

use super::ids::EntityId;
use crate::store::{ReadOnlyStore, StoreError};

// --- errors ----------------------------------------------------------------

/// Why a [`CalendarStructure`] declaration is malformed (§3.4 structure
/// declaration).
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

impl std::fmt::Display for StructureFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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
/// Display messages are deterministic and byte-identical to the server's.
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

impl std::fmt::Display for CalendarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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

/// Calendar-state failures reachable on the read surface (the server's
/// full enum covers write paths too; Display strings for these variants
/// are byte-identical).
#[derive(Debug)]
pub enum CalendarStateError {
    /// The store layer failed.
    Store(StoreError),
    /// A stored structure blob does not parse as a calendar declaration.
    CorruptStructure { raw: String },
}

impl std::fmt::Display for CalendarStateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::CorruptStructure { raw } => {
                write!(f, "stored calendar structure does not parse: {raw}")
            }
        }
    }
}

impl std::error::Error for CalendarStateError {}

impl From<StoreError> for CalendarStateError {
    fn from(e: StoreError) -> Self {
        CalendarStateError::Store(e)
    }
}

// --- dates -------------------------------------------------------------------

/// An in-game date as an absolute day number (§3.4 date type).
///
/// Day 0 is the first day of year 1, month 1, day 1 of the declared
/// structure; day numbers never go negative (arithmetic before the epoch
/// is [`CalendarError::DayBeforeEpoch`], not a wraparound). The number is
/// the only state: everything else — year, month, day-of-month, weekday,
/// festivals — is derived on demand from the structure declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date(i64);

impl Date {
    /// The absolute day number carried by this date.
    pub const fn day_number(self) -> i64 {
        self.0
    }

    /// Build a date from an absolute day number. Day numbers are
    /// non-negative; anything earlier is [`CalendarError::DayBeforeEpoch`].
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
/// declared month, day 1 the first day of that month.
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
                fault: StructureFault::NoMonths,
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

// --- declarations -----------------------------------------------------------

/// One epoch of the timeline (§3.4). An epoch is a naming band over the
/// absolute day line, not a separate arithmetic space: date arithmetic is
/// epoch-independent, and epochs only affect in-fiction rendering (name +
/// the year number counted from the epoch's start).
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
/// festival enumeration derives from these fields — no cycle length is
/// ever hard-coded.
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
    /// Weekday names, one per `week_length` slot (index `i` is the name of
    /// weekday `i`, where weekday 0 is the first day of the calendar).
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
    /// `validate` before any arithmetic runs on the server side).
    pub fn year_length(&self) -> u32 {
        self.months.iter().map(|m| m.length).sum()
    }
}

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
/// The server's `DeclaredCalendar` wrapper — the runtime-binding seam:
/// the manifest-chosen calendar module resolves to a stored declaration,
/// and this wrapper makes it a surface consumers can call.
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

// --- state reads (§3.4 store-backed state) ------------------------------------

fn text(row: &doltlite::Row, idx: usize, column: &str) -> Result<String, CalendarStateError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| CalendarStateError::CorruptStructure {
            raw: format!("missing or non-text column {column}"),
        })
}

/// Parse a stored structure blob; a corrupt cell is a NAMED error (the
/// T6 N3 split: dangling refs are collected by the report and never
/// fatal, but corrupt structure cells surface by name on read).
fn parse_structure(raw: &str) -> Result<CalendarStructure, CalendarStateError> {
    serde_json::from_str(raw).map_err(|e| CalendarStateError::CorruptStructure {
        raw: format!("{e}"),
    })
}

/// Read one declaration; `None` when the id was never declared. The
/// stored blob parses through serde — a corrupt cell is a named error,
/// never a silent default.
pub fn get_declaration(
    store: &ReadOnlyStore,
    id: &EntityId,
) -> Result<Option<CalendarStructure>, CalendarStateError> {
    let rows = store.query(
        "SELECT structure FROM cal_declarations WHERE cal_id = ?",
        &[doltlite::Value::Text(id.as_str().to_string())],
    )?;
    match rows.first() {
        Some(row) => Ok(Some(parse_structure(&text(row, 0, "structure")?)?)),
        None => Ok(None),
    }
}

/// The play-state current day, or `None` before the play state is
/// initialized.
pub fn get_current_day(store: &ReadOnlyStore) -> Result<Option<i64>, CalendarStateError> {
    let rows = store.query("SELECT current_day FROM calendar_state WHERE id = 1", &[])?;
    match rows.first() {
        Some(row) => match row.get(0) {
            Some(v) => Ok(Some(v.as_i64().ok_or_else(|| {
                CalendarStateError::CorruptStructure {
                    raw: "current_day is not an integer".to_string(),
                }
            })?)),
            None => Ok(None),
        },
        None => Ok(None),
    }
}
