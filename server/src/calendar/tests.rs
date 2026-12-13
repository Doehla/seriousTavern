//! Unit tests for the calendar module (§3.4): round-trip arithmetic over
//! two different declarations (pluggability), day-rollover boundaries,
//! deterministic formatting, festival enumeration, and error paths.
//! Deterministic: no clock, no randomness, no IO.

use super::date::{Date, Ymd};
use super::errors::{CalendarError, StructureFault};
use super::standard::{Standard7x12, standard_7x12};
use super::structure::{CalendarStructure, EpochDecl, FestivalDecl, MonthDecl};
use super::surface::CalendarSurface;

/// Second, deliberately different declaration (§3.4 pluggability proof):
/// 10-day week, 8-month year with irregular month lengths (40, 35, 38,
/// 41, 36, 39, 37, 45 → a 311-day year), two epochs split at the year-2
/// boundary, in-fiction names throughout. Same code path as
/// [`Standard7x12`], different data ⇒ different calendar.
fn irregular_structure() -> CalendarStructure {
    CalendarStructure {
        name: "Irregular 10x8".to_string(),
        epochs: vec![
            EpochDecl {
                name: "First Age".to_string(),
                start_day: 0,
            },
            EpochDecl {
                name: "Second Age".to_string(),
                start_day: 311,
            },
        ],
        week_length: 10,
        week_names: (1..=10)
            .map(|n| format!("Tensday {n}"))
            .collect::<Vec<String>>(),
        months: [
            ("Frimple", 40),
            ("Bloom", 35),
            ("Sol", 38),
            ("Highsun", 41),
            ("Harvest", 36),
            ("Rain", 39),
            ("Mist", 37),
            ("Frost", 45),
        ]
        .into_iter()
        .map(|(name, length)| MonthDecl {
            name: name.to_string(),
            length,
        })
        .collect(),
        day_label: "day".to_string(),
        festivals: vec![
            FestivalDecl {
                name: "Firstfall".to_string(),
                month: 1,
                day: 1,
            },
            FestivalDecl {
                name: "Longnight".to_string(),
                month: 7,
                day: 13,
            },
        ],
    }
}

/// A surface implementation over the irregular declaration — proves the
/// trait accepts arbitrary declarations with only `structure` supplied
/// (all other capabilities are the structure-derived defaults).
struct IrregularCalendar(CalendarStructure);

impl CalendarSurface for IrregularCalendar {
    fn structure(&self) -> &CalendarStructure {
        &self.0
    }
}

fn standard() -> Standard7x12 {
    Standard7x12::new()
}

fn irregular() -> IrregularCalendar {
    let structure = irregular_structure();
    structure.validate().expect("test fixture must be valid");
    IrregularCalendar(structure)
}

// 1. §3.4 date arithmetic round-trips on the default structure:
//    day ↔ (year, month, day), known anchors, and exhaustive round-trip.
#[test]
fn date_roundtrip_default_structure() {
    let cal = standard();
    // Known anchors for the 12×30 baseline.
    for (day, expected) in [
        (
            0,
            Ymd {
                year: 1,
                month: 1,
                day: 1,
            },
        ),
        (
            1,
            Ymd {
                year: 1,
                month: 1,
                day: 2,
            },
        ),
        (
            29,
            Ymd {
                year: 1,
                month: 1,
                day: 30,
            },
        ),
        (
            30,
            Ymd {
                year: 1,
                month: 2,
                day: 1,
            },
        ),
        (
            359,
            Ymd {
                year: 1,
                month: 12,
                day: 30,
            },
        ),
        (
            360,
            Ymd {
                year: 2,
                month: 1,
                day: 1,
            },
        ),
        (
            434,
            Ymd {
                year: 2,
                month: 3,
                day: 15,
            },
        ),
    ] {
        let date = Date::try_from_day_number(day).unwrap();
        assert_eq!(
            cal.decompose(date).unwrap(),
            expected,
            "day {day} decomposed wrong"
        );
        assert_eq!(
            cal.compose(expected).unwrap(),
            date,
            "Ymd {expected:?} composed wrong"
        );
    }
    // Exhaustive round-trip over two calendar years.
    for day in 0..=720i64 {
        let date = Date::try_from_day_number(day).unwrap();
        let ymd = cal.decompose(date).unwrap();
        assert_eq!(
            cal.compose(ymd).unwrap(),
            date,
            "round-trip broke at day {day}"
        );
    }
}

// 2. Same round-trip over the second, different declaration: irregular
//    month lengths and a 10-day week, both epochs covered.
#[test]
fn date_roundtrip_irregular_structure() {
    let cal = irregular();
    // Month offsets: 40, 35, 38, 41, 36, 39, 37, 45 (year = 311 days).
    for (day, expected) in [
        (
            0,
            Ymd {
                year: 1,
                month: 1,
                day: 1,
            },
        ),
        (
            39,
            Ymd {
                year: 1,
                month: 1,
                day: 40,
            },
        ),
        (
            40,
            Ymd {
                year: 1,
                month: 2,
                day: 1,
            },
        ),
        (
            265,
            Ymd {
                year: 1,
                month: 7,
                day: 37,
            },
        ),
        (
            266,
            Ymd {
                year: 1,
                month: 8,
                day: 1,
            },
        ),
        (
            310,
            Ymd {
                year: 1,
                month: 8,
                day: 45,
            },
        ),
        (
            311,
            Ymd {
                year: 2,
                month: 1,
                day: 1,
            },
        ),
        (
            360,
            Ymd {
                year: 2,
                month: 2,
                day: 10,
            },
        ),
    ] {
        let date = Date::try_from_day_number(day).unwrap();
        assert_eq!(
            cal.decompose(date).unwrap(),
            expected,
            "day {day} decomposed wrong"
        );
        assert_eq!(
            cal.compose(expected).unwrap(),
            date,
            "Ymd {expected:?} composed wrong"
        );
    }
    // Exhaustive round-trip over ~2.3 years (both epochs).
    for day in 0..=720i64 {
        let date = Date::try_from_day_number(day).unwrap();
        let ymd = cal.decompose(date).unwrap();
        assert_eq!(
            cal.compose(ymd).unwrap(),
            date,
            "round-trip broke at day {day}"
        );
    }
}

// 3. Pluggability: the same code path over the two declarations yields
//    correct but different calendars for the same day numbers.
#[test]
fn same_day_number_different_calendars() {
    let std = standard();
    let irr = irregular();
    // Day 311: end-of-year-1 territory on the standard, epoch-2 new year
    // on the irregular declaration.
    let day = Date::try_from_day_number(311).unwrap();
    assert_eq!(
        std.decompose(day).unwrap(),
        Ymd {
            year: 1,
            month: 11,
            day: 12
        }
    );
    assert_eq!(
        irr.decompose(day).unwrap(),
        Ymd {
            year: 2,
            month: 1,
            day: 1
        }
    );
    // Conversely, new year of year 2 lands on different day numbers.
    let new_year = Ymd {
        year: 2,
        month: 1,
        day: 1,
    };
    assert_eq!(
        std.compose(new_year).unwrap(),
        Date::try_from_day_number(360).unwrap()
    );
    assert_eq!(
        irr.compose(new_year).unwrap(),
        Date::try_from_day_number(311).unwrap()
    );
}
// 4. §3.4 day-rollover detection: fires exactly at day boundaries,
//    never mid-day. `Date` is day-granular, so a mid-day state is not
//    representable at all — the structural guarantee this test pins: the
//    predicate is false for every repeated observation within a day and
//    true for every forward crossing, on both declarations.
#[test]
fn day_rollover_fires_at_boundaries_only() {
    let cal = standard();
    for day in 0..=365i64 {
        let date = Date::try_from_day_number(day).unwrap();
        let next = Date::try_from_day_number(day + 1).unwrap();
        // Never mid-day: re-observing the same day never fires.
        assert!(!cal.day_rollover(date, date), "day {day} fired on itself");
        assert!(
            !cal.day_rollover(date, cal.shift_days(date, 0).unwrap()),
            "day {day} fired on a zero shift"
        );
        // Fires exactly at the boundary.
        assert!(
            cal.day_rollover(date, next),
            "day {day}→{} did not fire",
            day + 1
        );
        // Forward multi-day crossings fire; backward moves do not.
        assert!(cal.day_rollover(date, Date::try_from_day_number(day + 5).unwrap()));
        assert!(!cal.day_rollover(next, date), "backward move fired");
    }
    // Same predicate over the second declaration — data-driven surface.
    let irr = irregular();
    let date = Date::try_from_day_number(0).unwrap();
    let next = Date::try_from_day_number(1).unwrap();
    assert!(!irr.day_rollover(date, date));
    assert!(irr.day_rollover(date, next));
}

// 5. §3.4 formatting: both renderings are deterministic strings derived
//    from the declaration (month names, week names, day numbering); no
//    locale, no clock. Exact expected strings pin the formats.
#[test]
fn formatting_is_deterministic() {
    let cal = standard();
    // Standard baseline: numbered placeholder names, 7-day week.
    let day0 = Date::try_from_day_number(0).unwrap();
    assert_eq!(
        cal.format_player(day0).unwrap(),
        "Year 1, Month 1 1 (Weekday 1)"
    );
    assert_eq!(
        cal.format_in_fiction(day0).unwrap(),
        "Standard Era, Year 1, Month 1 1 (Weekday 1)"
    );
    // Day 360: year 2, weekday index 360 % 7 = 3 → Weekday 4.
    let day360 = Date::try_from_day_number(360).unwrap();
    assert_eq!(
        cal.format_player(day360).unwrap(),
        "Year 2, Month 1 1 (Weekday 4)"
    );
    assert_eq!(
        cal.format_in_fiction(day360).unwrap(),
        "Standard Era, Year 2, Month 1 1 (Weekday 4)"
    );
    // Irregular declaration: in-fiction names, 10-day week, epoch switch
    // at day 311.
    let irr = irregular();
    assert_eq!(
        irr.format_player(day0).unwrap(),
        "Year 1, Frimple 1 (Tensday 1)"
    );
    assert_eq!(
        irr.format_in_fiction(day0).unwrap(),
        "First Age, Year 1, Frimple 1 (Tensday 1)"
    );
    let day311 = Date::try_from_day_number(311).unwrap();
    assert_eq!(
        irr.format_player(day311).unwrap(),
        "Year 2, Frimple 1 (Tensday 2)"
    );
    assert_eq!(
        irr.format_in_fiction(day311).unwrap(),
        "Second Age, Year 1, Frimple 1 (Tensday 2)"
    );
    // Determinism is carried by the pinned exact-string assertions above:
    // both renderings over both declarations are pure functions of the
    // declaration + day number, and their outputs are pinned here.
}

// 6. §3.4 festival/hook points enumerate from declared data: declared
//    named dates recur yearly and nothing else fires.
#[test]
fn festivals_enumerate_from_declaration() {
    let cal = standard();
    // Declared: New Year at month 1 day 1 — fires on both years' day 0.
    let names = |date: Date| {
        cal.festivals_on(date)
            .unwrap()
            .into_iter()
            .map(|f| f.name)
            .collect::<Vec<String>>()
    };
    assert_eq!(names(Date::try_from_day_number(0).unwrap()), ["New Year"]);
    assert_eq!(names(Date::try_from_day_number(360).unwrap()), ["New Year"]);
    assert!(names(Date::try_from_day_number(1).unwrap()).is_empty());
    assert!(names(Date::try_from_day_number(359).unwrap()).is_empty());
    // Irregular declaration: two declared festivals, exact days.
    let irr = irregular();
    let irr_names = |date: Date| {
        irr.festivals_on(date)
            .unwrap()
            .into_iter()
            .map(|f| f.name)
            .collect::<Vec<String>>()
    };
    // Firstfall at (1, 1) → day 0 and day 311; Longnight at (7, 13) →
    // day 229 + 12 = 241, recurs at 241 + 311 = 552.
    assert_eq!(
        irr_names(Date::try_from_day_number(0).unwrap()),
        ["Firstfall"]
    );
    assert_eq!(
        irr_names(Date::try_from_day_number(311).unwrap()),
        ["Firstfall"]
    );
    assert_eq!(
        irr_names(Date::try_from_day_number(241).unwrap()),
        ["Longnight"]
    );
    assert_eq!(
        irr_names(Date::try_from_day_number(552).unwrap()),
        ["Longnight"]
    );
    assert!(irr_names(Date::try_from_day_number(242).unwrap()).is_empty());
}

// 7. Error paths: named variants, no panics, total surface.
#[test]
fn error_paths_are_named_and_total() {
    // Day before the epoch.
    assert_eq!(
        Date::try_from_day_number(-1),
        Err(CalendarError::DayBeforeEpoch { day: -1 })
    );
    let cal = standard();
    assert_eq!(
        cal.shift_days(Date::try_from_day_number(0).unwrap(), -1),
        Err(CalendarError::DayBeforeEpoch { day: -1 })
    );
    // Out-of-range triples: bad year, unknown month, day past month end.
    let out_of_range =
        |year: i64, month: u32, day: u32| cal.compose(Ymd { year, month, day }).unwrap_err();
    assert_eq!(
        out_of_range(0, 1, 1),
        CalendarError::OutOfRange {
            year: 0,
            month: 1,
            day: 1
        }
    );
    assert_eq!(
        out_of_range(1, 0, 1),
        CalendarError::OutOfRange {
            year: 1,
            month: 0,
            day: 1
        }
    );
    assert_eq!(
        out_of_range(1, 13, 1),
        CalendarError::OutOfRange {
            year: 1,
            month: 13,
            day: 1
        }
    );
    assert_eq!(
        out_of_range(1, 1, 31),
        CalendarError::OutOfRange {
            year: 1,
            month: 1,
            day: 31
        }
    );
    // Malformed declarations are rejected by name.
    let mut no_months = irregular_structure();
    no_months.months.clear();
    assert_eq!(
        no_months.validate(),
        Err(CalendarError::InvalidStructure {
            fault: StructureFault::NoMonths
        })
    );
    let mut bad_week = standard_7x12();
    bad_week.week_names.pop();
    assert_eq!(
        bad_week.validate(),
        Err(CalendarError::InvalidStructure {
            fault: StructureFault::WeekLengthMismatch
        })
    );
    let mut mid_year_epoch = standard_7x12();
    mid_year_epoch.epochs.push(EpochDecl {
        name: "Late".to_string(),
        start_day: 100,
    });
    assert_eq!(
        mid_year_epoch.validate(),
        Err(CalendarError::InvalidStructure {
            fault: StructureFault::EpochMisplaced
        })
    );
    let mut bad_festival = standard_7x12();
    bad_festival.festivals.push(FestivalDecl {
        name: "Impossible".to_string(),
        month: 1,
        day: 31,
    });
    assert_eq!(
        bad_festival.validate(),
        Err(CalendarError::InvalidStructure {
            fault: StructureFault::FestivalOutOfRange
        })
    );
    // Month clamping across irregular lengths (declared policy).
    let irr = irregular();
    let last_of_frimple = irr
        .compose(Ymd {
            year: 1,
            month: 1,
            day: 40,
        })
        .unwrap();
    assert_eq!(
        irr.shift_months(last_of_frimple, 1).unwrap(),
        irr.compose(Ymd {
            year: 1,
            month: 2,
            day: 35
        })
        .unwrap(),
        "day must clamp to the shorter target month"
    );
    // Negative month shifts roll years correctly.
    assert_eq!(
        irr.shift_months(Date::try_from_day_number(311).unwrap(), -1)
            .unwrap(),
        irr.compose(Ymd {
            year: 1,
            month: 8,
            day: 1
        })
        .unwrap()
    );
    // Week shifts respect the declared week length (7 vs 10, not 7×2).
    assert_eq!(
        cal.shift_weeks(Date::try_from_day_number(0).unwrap(), 2)
            .unwrap(),
        Date::try_from_day_number(14).unwrap()
    );
    assert_eq!(
        irr.shift_weeks(Date::try_from_day_number(0).unwrap(), 2)
            .unwrap(),
        Date::try_from_day_number(20).unwrap()
    );
}

// 7b. Overflow policy (errors.rs): fallible operations stay total —
//     extreme inputs produce the named Overflow error, never a panic.
//     Pins the checked arithmetic in `Ymd::to_date` (compose) and
//     `shift_months`; payloads follow the module convention (offending
//     year for the compose path, input day number for the surface path,
//     matching shift_days/shift_weeks).
#[test]
fn overflow_policy_is_total() {
    let cal = standard();
    // Year-multiply overflow inside compose/to_date.
    assert_eq!(
        cal.compose(Ymd {
            year: i64::MAX,
            month: 1,
            day: 1
        }),
        Err(CalendarError::Overflow { day: i64::MAX })
    );
    // Month-index overflow inside shift_months (month 2 + i64::MAX).
    let day = cal
        .compose(Ymd {
            year: 1,
            month: 2,
            day: 1,
        })
        .unwrap();
    assert_eq!(
        cal.shift_months(day, i64::MAX),
        Err(CalendarError::Overflow {
            day: day.day_number()
        })
    );
}

// 7c. Month shifts across year boundaries (§3.4 duration arithmetic):
//     month positions roll years in both directions, the day clamps when
//     the target month is shorter, and shifting past the calendar's start
//     is a named OutOfRange — never a wraparound.
#[test]
fn month_shift_crosses_year_boundaries() {
    let cal = standard();
    // Month 12 + 1 month → month 1 of the next year, same day position.
    let dec15 = cal
        .compose(Ymd {
            year: 1,
            month: 12,
            day: 15,
        })
        .unwrap();
    assert_eq!(
        cal.shift_months(dec15, 1).unwrap(),
        cal.compose(Ymd {
            year: 2,
            month: 1,
            day: 15,
        })
        .unwrap(),
        "month 12 + 1 must roll into next year's month 1"
    );
    // +12 months lands exactly one declared year later.
    assert_eq!(
        cal.shift_months(Date::try_from_day_number(0).unwrap(), 12)
            .unwrap(),
        Date::try_from_day_number(360).unwrap()
    );
    // Before the calendar: year 1 month 1 − 1 month is out of range
    // (year 0 does not exist; no wraparound to the year's end).
    assert_eq!(
        cal.shift_months(Date::try_from_day_number(0).unwrap(), -1)
            .unwrap_err(),
        CalendarError::OutOfRange {
            year: 0,
            month: 12,
            day: 1
        }
    );
    // Irregular: negative roll across the year boundary keeps the day
    // when the target month is long enough (year 2 month 1 day 40 →
    // year 1 month 8 day 40, both declarations' months ≥ 40 days).
    let irr = irregular();
    let y2m1d40 = irr
        .compose(Ymd {
            year: 2,
            month: 1,
            day: 40,
        })
        .unwrap();
    assert_eq!(
        irr.shift_months(y2m1d40, -1).unwrap(),
        irr.compose(Ymd {
            year: 1,
            month: 8,
            day: 40,
        })
        .unwrap(),
        "negative month roll must cross the year boundary correctly"
    );
    // Negative shift clamps the day down into a shorter month (month 8's
    // day 45 → month 7's last day, 37), mirroring the positive clamp.
    assert_eq!(
        irr.shift_months(Date::try_from_day_number(310).unwrap(), -1)
            .unwrap(),
        irr.compose(Ymd {
            year: 1,
            month: 7,
            day: 37,
        })
        .unwrap(),
        "day must clamp to the shorter target month on negative shifts"
    );
}

// 8. The baseline declaration matches §3.4's "7-day week, 12-month
//    system" and validates; the surface is consumable as `dyn` (the
//    §3.4 selection requirement: consumers never name a concrete
//    calendar).
#[test]
fn baseline_declaration_and_dyn_surface() {
    let structure = standard_7x12();
    structure.validate().expect("baseline must validate");
    assert_eq!(structure.week_length, 7);
    assert_eq!(structure.months.len(), 12);
    assert_eq!(structure.year_length(), 360);
    // Consume both implementations through the trait object only.
    fn render(surface: &dyn CalendarSurface, day: i64) -> String {
        surface
            .format_player(Date::try_from_day_number(day).unwrap())
            .unwrap()
    }
    let std = standard();
    let irr = irregular();
    assert_eq!(render(&std, 0), "Year 1, Month 1 1 (Weekday 1)");
    assert_eq!(render(&irr, 0), "Year 1, Frimple 1 (Tensday 1)");
    assert_ne!(render(&std, 0), render(&irr, 0));
    // The default impl matches the declaration function exactly.
    assert_eq!(*std.structure(), structure);
}
