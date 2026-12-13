//! The default §3.4 calendar: **Standard7x12** — a 7-day week, 12-month
//! year — shipped as baseline data. The declaration ([`standard_7x12`])
//! is plain data of the same [`CalendarStructure`] type any fantasy
//! calendar declares; [`Standard7x12`] is the surface implementation
//! consuming it. Consumers depend on the [`CalendarSurface`] trait only,
//! never on this concrete default (§3.4).
//!
//! Baseline choices (recorded per the ticket):
//! - Year: 12 months × 30 days = a 360-day year. Regular and clean; the
//!   7-day week need not divide the year (as in real calendars).
//! - Neutral placeholder names ("Month 1"…, "Weekday 1"…): fantasy
//!   campaigns override them with in-fiction names in their own
//!   declarations — the structure is data, names included.
//! - One epoch ("Standard Era") starting at day 0, and one declared
//!   festival ("New Year", month 1 day 1) so the festival capability is
//!   exercised out of the box; campaigns add their own.

use super::structure::{CalendarStructure, EpochDecl, FestivalDecl, MonthDecl};
use super::surface::CalendarSurface;

/// The baseline §3.4 declaration: 7-day week, 12-month year
/// (§3.4: "Default: 7-day week, 12-month system", shipped with the
/// baseline; id `cal.module.standard-7-12`, §1.2).
///
/// Pure data: every cycle length lives in the returned declaration, never
/// in code. The declaration is fixed and known-valid, so this unwraps the
/// validation result; tests assert validity rather than trusting it.
pub fn standard_7x12() -> CalendarStructure {
    let structure = CalendarStructure {
        name: "Standard 7x12".to_string(),
        epochs: vec![EpochDecl {
            name: "Standard Era".to_string(),
            start_day: 0,
        }],
        week_length: 7,
        week_names: (1..=7)
            .map(|n| format!("Weekday {n}"))
            .collect::<Vec<String>>(),
        months: (1..=12)
            .map(|n| MonthDecl {
                name: format!("Month {n}"),
                length: 30,
            })
            .collect(),
        day_label: "day".to_string(),
        festivals: vec![FestivalDecl {
            name: "New Year".to_string(),
            month: 1,
            day: 1,
        }],
    };
    structure.validate().expect(
        "the Standard7x12 baseline declaration is fixed and must be valid; \
         this panic means the declaration data above was edited incorrectly",
    );
    structure
}

/// The default §3.4 calendar surface: [`standard_7x12`] consumed through
/// the [`CalendarSurface`] trait.
///
/// Thin on purpose — all behaviour is the trait's structure-derived
/// default; this type only carries the declaration. Alternative calendars
/// are declared the same way (own structure, own surface impl), and no
/// consumer special-cases this one (§3.4).
#[derive(Debug, Clone, PartialEq)]
pub struct Standard7x12 {
    structure: CalendarStructure,
}

impl Standard7x12 {
    /// Build the default calendar from the baseline declaration.
    pub fn new() -> Self {
        Self {
            structure: standard_7x12(),
        }
    }
}

impl Default for Standard7x12 {
    fn default() -> Self {
        Self::new()
    }
}

impl CalendarSurface for Standard7x12 {
    fn structure(&self) -> &CalendarStructure {
        &self.structure
    }
}
