//! Validation harness for task 0009 (decision D3, amended 2026-12-18):
//! loads the gitignored Mage: The Awakening sample pack under
//! `sample_settings/mage_the_awakening/` via the production loader and
//! pins the pack's load state. Kept as a skip-capable dev tool — the
//! repo's only pack-loading check (gap seed G-15) — and it skips when
//! the gitignored pack is absent, so fresh clones stay green
//! (pattern: game_pack.rs).

use std::path::Path;

use serious_tavern::game::load_game_pack;
use serious_tavern::store::LoreTier;
use serious_tavern::visibility::Visibility;

#[test]
fn sample_pack_mta_loads() {
    // Resolve the pack dir robustly from the crate manifest, independent
    // of the test runner's working directory.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sample_settings/mage_the_awakening");

    // The pack is gitignored (task 0009 scope): fresh clones and CI do
    // not have it. Skip loudly instead of failing.
    if !dir.exists() {
        eprintln!(
            "sample pack absent at {} — skipping (gitignored)",
            dir.display()
        );
        return;
    }

    let loaded = load_game_pack(&dir).expect("sample pack loads");
    let pack = &loaded.pack;

    // Manifest identity (decision D1: slug matches the source book).
    assert_eq!(pack.slug, "mage_the_awakening");
    assert_eq!(pack.version, 1);

    // T2 state: rules.json carries the full rule system — six modules and
    // 54 entries (38 trackers + 9 checks + 7 procedures).
    assert_eq!(pack.modules.len(), 6, "T2 pins six rule modules");
    assert_eq!(pack.entries.len(), 54, "T2 pins 54 rule entries");
    let kind = |e: &serious_tavern::game::EntryRec| e.kind;
    assert_eq!(
        pack.entries
            .iter()
            .filter(|e| kind(e) == serious_tavern::rules::RuleKind::Tracker)
            .count(),
        38,
        "38 tracker entries"
    );
    assert_eq!(
        pack.entries
            .iter()
            .filter(|e| kind(e) == serious_tavern::rules::RuleKind::Check)
            .count(),
        9,
        "9 check entries"
    );
    assert_eq!(
        pack.entries
            .iter()
            .filter(|e| kind(e) == serious_tavern::rules::RuleKind::Procedure)
            .count(),
        7,
        "7 procedure entries"
    );

    // T3 state: lore.json carries the 18-entry cosmology/path/order/
    // consilium corpus (spec t3-spec-A); pinned by kind distribution,
    // tier markers, and visibility.
    assert_eq!(pack.lore.len(), 18, "T3 pins 18 lore entries");
    let lore_kind_count = |k: &str| pack.lore.iter().filter(|e| e.kind == k).count();
    assert_eq!(lore_kind_count("cosmology"), 4, "4 cosmology entries");
    assert_eq!(lore_kind_count("magic"), 1, "1 magic entry");
    assert_eq!(lore_kind_count("backdrop"), 2, "2 backdrop entries");
    assert_eq!(lore_kind_count("path"), 5, "5 path entries");
    assert_eq!(lore_kind_count("order"), 5, "5 order entries");
    assert_eq!(lore_kind_count("consilium"), 1, "1 consilium entry");
    // Tier: exactly one evolving entry (the local Consilium framework);
    // everything else is a fixed point.
    let evolving: Vec<_> = pack
        .lore
        .iter()
        .filter(|e| e.tier == LoreTier::Evolving)
        .collect();
    assert_eq!(evolving.len(), 1, "exactly one evolving lore entry");
    assert_eq!(
        evolving[0].id.as_str(),
        "lore.consilium.local-framework",
        "the evolving entry is the local Consilium framework"
    );
    assert_eq!(
        evolving[0].scope_anchor.as_str(),
        "scope.locale.great-house",
        "the Consilium framework anchors to the Great House"
    );
    // Visibility: the sample pack is fully player-facing.
    assert!(
        pack.lore.iter().all(|e| e.visibility == Visibility::Player),
        "all lore entries are player-visible"
    );

    // T3 state: scope.json declares the metro/district/locale hierarchy
    // and the seven Boston-area instances (spec t3-spec-B §2-§3).
    assert_eq!(pack.scope_kinds.len(), 3, "T3 pins 3 scope kinds");
    let scope_kind = |k: &str| {
        pack.scope_kinds
            .iter()
            .find(|r| r.kind == k)
            .unwrap_or_else(|| panic!("scope kind {k} declared"))
    };
    assert_eq!(scope_kind("metro").parent_kind, None, "metro is root");
    assert_eq!(
        scope_kind("district").parent_kind.as_deref(),
        Some("metro"),
        "district hangs off metro"
    );
    assert_eq!(
        scope_kind("locale").parent_kind.as_deref(),
        Some("district"),
        "locale hangs off district"
    );
    assert_eq!(pack.scope_instances.len(), 7, "T3 pins 7 scope instances");
    let instance = |id: &str| {
        pack.scope_instances
            .iter()
            .find(|r| r.id.as_str() == id)
            .unwrap_or_else(|| panic!("scope instance {id} declared"))
    };
    assert_eq!(
        instance("scope.metro.boston").parent,
        None,
        "Boston is root"
    );
    for district in [
        "scope.district.back-bay",
        "scope.district.beacon-hill",
        "scope.district.fenway",
    ] {
        assert_eq!(
            instance(district).parent.as_ref().map(|p| p.as_str()),
            Some("scope.metro.boston"),
            "{district} hangs off Boston"
        );
    }
    for (locale, parent) in [
        ("scope.locale.great-house", "scope.district.back-bay"),
        ("scope.locale.emerald-scroll", "scope.district.beacon-hill"),
        ("scope.locale.dormant-hallow", "scope.district.fenway"),
    ] {
        assert_eq!(
            instance(locale).parent.as_ref().map(|p| p.as_str()),
            Some(parent),
            "{locale} hangs off {parent}"
        );
    }

    // T3 state: calendar.json declares one 7x12 Gregorian calendar with
    // one epoch and five festivals (spec t3-spec-B §4).
    assert_eq!(pack.calendars.len(), 1, "T3 pins one calendar");
    let (cal_id, cal) = &pack.calendars[0];
    assert_eq!(cal_id.as_str(), "cal.module.boston-standard");
    assert_eq!(cal.months.len(), 12, "12 months per year");
    assert_eq!(cal.year_length(), 365, "standard 365-day year");
    assert_eq!(cal.week_length, 7, "7-day weeks");
    assert_eq!(cal.week_names.len(), 7, "one name per weekday");
    assert_eq!(cal.epochs.len(), 1, "one epoch");
    assert_eq!(cal.epochs[0].start_day, 0, "first epoch starts at day 0");
    assert_eq!(cal.festivals.len(), 5, "five festivals declared");

    // The remaining content files stay empty until later tickets.
    assert!(pack.events.is_empty(), "events must be empty");
    assert!(pack.characters.is_empty(), "characters must be empty");
    assert!(pack.orgs.is_empty(), "orgs must be empty");
    assert!(pack.items.is_empty(), "items must be empty");

    // Every entry ref, module_id, scope anchor, and scope parent resolves
    // in-file (T2/T3 authored the refs closed over the pack), so the
    // pack-wide dangling report must be empty (load-time policy, §1.2).
    assert!(loaded.dangling.is_empty(), "dangling report must be empty");

    // Content identity (D7): sha256 hex, present on every successful load.
    assert_eq!(loaded.content_hash.len(), 64);
    assert!(loaded.content_hash.chars().all(|c| c.is_ascii_hexdigit()));
}
