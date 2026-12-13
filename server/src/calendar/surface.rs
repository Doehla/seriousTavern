//! The §3.4 calendar handle surface: [`CalendarSurface`], the contract
//! every calendar implementation provides.
//!
//! Design decision (ticket-pinned): a **trait**, not a wrapper type.
//! Consumers bind to the trait (or `dyn CalendarSurface`) and never to a
//! concrete calendar, so fantasy calendars are alternative declarations of
//! the same surface with zero consumer changes (§3.4: "consumers never
//! special-case a concrete calendar"). The five §3.4 capabilities are
//! trait methods; the five have **default implementations derived purely
//! from the structure declaration**, so an implementation only declares
//! data ([`structure`](CalendarSurface::structure)) and inherits
//! consistent arithmetic/rollover/formatting/festival behaviour — one code
//! path over different declarations is exactly what makes the surface
//! pluggable. The trait is object-safe for runtime selection (the
//! manifest-chosen module, §3.4).
//!
//! Ambiguity note (recorded per the ticket): §3.4 describes day-rollover
//! detection as "when an in-game day ends", but this module is pure logic
//! with day-granular [`Date`]s and no clock. The surface therefore exposes
//! the trigger as a **predicate over two observed dates**
//! ([`day_rollover`](CalendarSurface::day_rollover)): a boundary fires
//! exactly when the day number advances. "Never mid-day" holds by
//! construction — a mid-day state is not representable in a day-granular
//! date type. The §7.1 tick supplies the observations; no tick loop lives
//! here.

use super::date::{Date, Ymd};
use super::errors::CalendarError;
use super::structure::{CalendarStructure, FestivalDecl};

/// The standard calendar handle surface (§3.4): the contract all
/// calendar-dependent functionality depends on, with concrete calendars as
/// declared implementations of it.
///
/// Capabilities (all §3.4 bullets): structure declaration, date
/// arithmetic, day-rollover detection, formatting/rendering, and
/// festival/hook points.
pub trait CalendarSurface {
    /// Capability 1 — structure declaration: the data this calendar's
    /// cycles are declared from (§3.4: "declared as data, not hard-coded
    /// cycles"). Every other capability derives from this.
    fn structure(&self) -> &CalendarStructure;

    // --- capability 2: date arithmetic ------------------------------------

    /// Decompose a date into (year, month, day) per the declaration.
    fn decompose(&self, date: Date) -> Result<Ymd, CalendarError> {
        Ymd::from_date(date, self.structure())
    }

    /// Compose a date from a (year, month, day) triple, validated against
    /// the declaration.
    fn compose(&self, ymd: Ymd) -> Result<Date, CalendarError> {
        ymd.to_date(self.structure())
    }

    /// Add/subtract a number of days (§3.4: "add/subtract ... dates").
    /// Comparison is plain [`Ord`] on [`Date`] (day-number order); no
    /// method needed.
    fn shift_days(&self, date: Date, delta: i64) -> Result<Date, CalendarError> {
        let day = date
            .day_number()
            .checked_add(delta)
            .ok_or(CalendarError::Overflow {
                day: date.day_number(),
            })?;
        Date::try_from_day_number(day)
    }

    /// Add/subtract whole weeks — duration arithmetic that respects the
    /// declared week length (§3.4), not a hard-coded 7.
    fn shift_weeks(&self, date: Date, weeks: i64) -> Result<Date, CalendarError> {
        let week = i64::from(self.structure().week_length);
        let delta = weeks.checked_mul(week).ok_or(CalendarError::Overflow {
            day: date.day_number(),
        })?;
        self.shift_days(date, delta)
    }

    /// Add/subtract whole months — duration arithmetic that respects the
    /// declared month lengths (§3.4). Months are added as calendar
    /// positions (month index within the year, rolling years); if the
    /// target month is shorter than the source day, the day **clamps** to
    /// the target month's declared length (the only total policy for
    /// irregular months: 30th of a 30-day month + 1 month → last day of a
    /// shorter month).
    fn shift_months(&self, date: Date, months: i64) -> Result<Date, CalendarError> {
        let structure = self.structure();
        if structure.months.is_empty() {
            return Err(CalendarError::InvalidStructure {
                fault: super::errors::StructureFault::NoMonths,
            });
        }
        // `months.len()` fits i64 on every platform this crate targets;
        // the fallback keeps the function total by construction.
        let month_count = i64::try_from(structure.months.len()).unwrap_or(i64::MAX);
        let ymd = self.decompose(date)?;
        // Checked arithmetic keeps the fallible surface total (the
        // `Overflow` policy); siblings `shift_days`/`shift_weeks` carry
        // the input date as the overflow payload — same here.
        let month_index =
            (ymd.month as i64 - 1)
                .checked_add(months)
                .ok_or(CalendarError::Overflow {
                    day: date.day_number(),
                })?;
        // Euclidean split keeps `target_index` in `[0, month_count)` and
        // folds the year delta correctly for negative `months` too.
        let year_delta = month_index.div_euclid(month_count);
        let target_index = month_index.rem_euclid(month_count);
        let target = structure.months[target_index as usize].length;
        self.compose(Ymd {
            year: ymd
                .year
                .checked_add(year_delta)
                .ok_or(CalendarError::Overflow {
                    day: date.day_number(),
                })?,
            month: target_index as u32 + 1,
            day: ymd.day.min(target),
        })
    }

    // --- capability 3: day-rollover detection ------------------------------

    /// Day-rollover detection (§3.4; the §7.1 day-rollover tick trigger):
    /// true exactly when `current` advances past `previous`'s day — i.e.
    /// when an in-game day boundary has been crossed since the previous
    /// observation. Pure predicate over the observation pair; no tick
    /// loop, no clock (see module docs for the ambiguity note).
    fn day_rollover(&self, previous: Date, current: Date) -> bool {
        current.day_number() > previous.day_number()
    }

    // --- capability 4: formatting/rendering ---------------------------------

    /// Player-friendly rendering (§3.4): absolute year, declared month
    /// name, day number, and weekday name — all from the declaration.
    /// Deterministic: no locale, no clock.
    ///
    /// Format: `Year {year}, {month} {day} ({weekday})`.
    fn format_player(&self, date: Date) -> Result<String, CalendarError> {
        let structure = self.structure();
        let ymd = self.decompose(date)?;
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
    fn format_in_fiction(&self, date: Date) -> Result<String, CalendarError> {
        let structure = self.structure();
        let ymd = self.decompose(date)?;
        let month = &structure.months[ymd.month as usize - 1];
        let weekday = weekday_name(structure, date)?;
        let year_length = i64::from(structure.year_length());
        let epoch = structure
            .epochs
            .iter()
            .rfind(|epoch| epoch.start_day <= date.day_number())
            .ok_or(CalendarError::InvalidStructure {
                fault: super::errors::StructureFault::EpochMisplaced,
            })?;
        // Epochs start on year boundaries (validated), so integer division
        // yields the epoch's own year number exactly.
        let year_in_epoch = date.day_number() / year_length - epoch.start_day / year_length + 1;
        Ok(format!(
            "{}, Year {}, {} {} ({weekday})",
            epoch.name, year_in_epoch, month.name, ymd.day
        ))
    }

    // --- capability 5: festival/hook points ---------------------------------

    /// Declared festivals falling on this date (§3.4: "declared named
    /// dates that other systems anchor to"), in declaration order. Pure
    /// enumeration over the declared festival data — nothing is scheduled
    /// or inferred here.
    fn festivals_on(&self, date: Date) -> Result<Vec<FestivalDecl>, CalendarError> {
        let ymd = self.decompose(date)?;
        Ok(self
            .structure()
            .festivals
            .iter()
            .filter(|festival| festival.month == ymd.month && festival.day == ymd.day)
            .cloned()
            .collect())
    }
}

/// Weekday name for a date, derived from the declaration: weekday index
/// `day_number % week_length` (day 0 is weekday 0 — the calendar's first
/// day). Total: rejects an undeclared week instead of dividing by zero.
fn weekday_name(structure: &CalendarStructure, date: Date) -> Result<&str, CalendarError> {
    if structure.week_length == 0 {
        return Err(CalendarError::InvalidStructure {
            fault: super::errors::StructureFault::WeekLengthMismatch,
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
            fault: super::errors::StructureFault::WeekLengthMismatch,
        })
}

// --- declared calendars --------------------------------------------------------------

/// Data-only [`CalendarSurface`] impl bound to a declared
/// [`CalendarStructure`] (§3.4: "declared as data, not hard-coded"; the
/// trait's default methods derive every capability from the structure, so
/// a fantasy calendar needs no new code — only a new declaration).
///
/// This is the runtime-binding seam: the manifest-chosen calendar module
/// (§3.4) resolves to a stored declaration, and this wrapper makes it a
/// surface consumers can call.
#[derive(Debug, Clone)]
pub struct DeclaredCalendar {
    structure: CalendarStructure,
}

impl DeclaredCalendar {
    /// Bind a surface to a declared structure.
    pub fn new(structure: CalendarStructure) -> Self {
        Self { structure }
    }
}

impl CalendarSurface for DeclaredCalendar {
    fn structure(&self) -> &CalendarStructure {
        &self.structure
    }
}
