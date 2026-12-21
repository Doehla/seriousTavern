//! Unit tests for the calendar pure core (§3.4): date round-trip
//! arithmetic over two different declarations (pluggability) and
//! deterministic formatting — the pure-logic tests moved here together
//! with the modules they exercise (task 0015-T0b); the surface/rollover
//! and error-path tests stay in the server's `calendar/tests.rs`.
//! Deterministic: no clock, no randomness, no IO.

use super::date::{Date, Ymd};
use super::structure::{CalendarStructure, EpochDecl, FestivalDecl, MonthDecl};
use super::surface::{format_in_fiction, format_player};

/// Second, deliberately different declaration (§3.4 pluggability proof):
/// 10-day week, 8-month year with irregular month lengths (40, 35, 38,
/// 41, 36, 39, 37, 45 → a 311-day year), two epochs split at the year-2
/// boundary, in-fiction names throughout. Same code path as
/// `Standard7x12`, different data ⇒ different calendar.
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

/// The baseline declaration (test-local copy of the server's
/// `standard_7x12` fixture data — the concrete baseline type stays
/// server-side): 7-day week, 12-month year, one epoch, one festival.
/// Pure data, fixed and known-valid.
fn standard_structure() -> CalendarStructure {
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
        "the standard baseline declaration is fixed and must be valid; \
         this panic means the declaration data above was edited incorrectly",
    );
    structure
}

fn standard() -> CalendarStructure {
    standard_structure()
}

fn irregular() -> CalendarStructure {
    let structure = irregular_structure();
    structure.validate().expect("test fixture must be valid");
    structure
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
            Ymd::from_date(date, &cal).unwrap(),
            expected,
            "day {day} decomposed wrong"
        );
        assert_eq!(
            expected.to_date(&cal).unwrap(),
            date,
            "Ymd {expected:?} composed wrong"
        );
    }
    // Exhaustive round-trip over two calendar years.
    for day in 0..=720i64 {
        let date = Date::try_from_day_number(day).unwrap();
        let ymd = Ymd::from_date(date, &cal).unwrap();
        assert_eq!(
            ymd.to_date(&cal).unwrap(),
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
            Ymd::from_date(date, &cal).unwrap(),
            expected,
            "day {day} decomposed wrong"
        );
        assert_eq!(
            expected.to_date(&cal).unwrap(),
            date,
            "Ymd {expected:?} composed wrong"
        );
    }
    // Exhaustive round-trip over ~2.3 years (both epochs).
    for day in 0..=720i64 {
        let date = Date::try_from_day_number(day).unwrap();
        let ymd = Ymd::from_date(date, &cal).unwrap();
        assert_eq!(
            ymd.to_date(&cal).unwrap(),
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
        Ymd::from_date(day, &std).unwrap(),
        Ymd {
            year: 1,
            month: 11,
            day: 12
        }
    );
    assert_eq!(
        Ymd::from_date(day, &irr).unwrap(),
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
        new_year.to_date(&std).unwrap(),
        Date::try_from_day_number(360).unwrap()
    );
    assert_eq!(
        new_year.to_date(&irr).unwrap(),
        Date::try_from_day_number(311).unwrap()
    );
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
        format_player(&cal, day0).unwrap(),
        "Year 1, Month 1 1 (Weekday 1)"
    );
    assert_eq!(
        format_in_fiction(&cal, day0).unwrap(),
        "Standard Era, Year 1, Month 1 1 (Weekday 1)"
    );
    // Day 360: year 2, weekday index 360 % 7 = 3 → Weekday 4.
    let day360 = Date::try_from_day_number(360).unwrap();
    assert_eq!(
        format_player(&cal, day360).unwrap(),
        "Year 2, Month 1 1 (Weekday 4)"
    );
    assert_eq!(
        format_in_fiction(&cal, day360).unwrap(),
        "Standard Era, Year 2, Month 1 1 (Weekday 4)"
    );
    // Irregular declaration: in-fiction names, 10-day week, epoch switch
    // at day 311.
    let irr = irregular();
    assert_eq!(
        format_player(&irr, day0).unwrap(),
        "Year 1, Frimple 1 (Tensday 1)"
    );
    assert_eq!(
        format_in_fiction(&irr, day0).unwrap(),
        "First Age, Year 1, Frimple 1 (Tensday 1)"
    );
    let day311 = Date::try_from_day_number(311).unwrap();
    assert_eq!(
        format_player(&irr, day311).unwrap(),
        "Year 2, Frimple 1 (Tensday 2)"
    );
    assert_eq!(
        format_in_fiction(&irr, day311).unwrap(),
        "Second Age, Year 1, Frimple 1 (Tensday 2)"
    );
    // Determinism is carried by the pinned exact-string assertions above:
    // both renderings over both declarations are pure functions of the
    // declaration + day number, and their outputs are pinned here.
}
