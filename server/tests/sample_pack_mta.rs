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

    // T5 state: events.json carries the four designed events (t5-spec §2),
    // chronological file order, every ref resolving to declared pack ids.
    assert_eq!(pack.events.len(), 4, "T5 pins four events");
    let event_ids: Vec<&str> = pack.events.iter().map(|e| e.event_id.as_str()).collect();
    assert_eq!(
        event_ids,
        [
            "event.scheduled.seachange-omen",
            "event.scheduled.consilium-moot",
            "event.scheduled.cabal-session",
            "event.scheduled.covenant-ritual",
        ],
        "event ids in chronological design order"
    );
    let anchors: Vec<&str> = pack
        .events
        .iter()
        .map(|e| e.scope_anchor.as_str())
        .collect();
    assert_eq!(
        anchors,
        [
            "scope.metro.boston",
            "scope.locale.great-house",
            "scope.locale.emerald-scroll",
            "scope.locale.dormant-hallow",
        ],
        "event anchors resolve to T3 scope instances"
    );
    let days: Vec<i64> = pack
        .events
        .iter()
        .map(|e| e.scheduled_date.day_number())
        .collect();
    assert_eq!(days, vec![171, 175, 178, 182], "scheduled days per §2.7");
    // The window exists only on the moot, ordered around its target day.
    assert!(pack.events[0].window_start.is_none() && pack.events[0].window_end.is_none());
    assert_eq!(
        pack.events[1].window_start.map(|d| d.day_number()),
        Some(173)
    );
    assert_eq!(pack.events[1].window_end.map(|d| d.day_number()), Some(177));
    // Review C-1: BOTH ends of BOTH non-moot events are pinned (a future
    // window on cabal-session's end or covenant-ritual's start must fail).
    for e in &pack.events[2..] {
        assert!(
            e.window_start.is_none() && e.window_end.is_none(),
            "non-moot events carry no scheduling window"
        );
    }
    // Flags + visibility vectors (t5-spec §2.1 matrix; the omen is the
    // pack's only GM-hidden beat — this pin keeps it from silently flipping).
    let vis: Vec<Visibility> = pack.events.iter().map(|e| e.visibility).collect();
    assert_eq!(
        vis,
        [
            Visibility::Gm,
            Visibility::Player,
            Visibility::Player,
            Visibility::Player,
        ],
        "visibility vector: omen gm-hidden, rest player-facing"
    );
    assert_eq!(
        pack.events
            .iter()
            .map(|e| e.player_agreed)
            .collect::<Vec<_>>(),
        vec![false, true, true, false]
    );
    assert_eq!(
        pack.events.iter().map(|e| e.undecided).collect::<Vec<_>>(),
        vec![true, false, false, true]
    );
    assert_eq!(
        pack.events
            .iter()
            .map(|e| e.world_event)
            .collect::<Vec<_>>(),
        vec![true, true, false, false]
    );
    // Prereq graph (DAG; every target strictly earlier — §2.1).
    assert!(pack.events[0].prereqs.is_empty());
    assert_eq!(
        pack.events[1]
            .prereqs
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>(),
        ["event.scheduled.seachange-omen"]
    );
    assert_eq!(
        pack.events[2]
            .prereqs
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>(),
        ["event.scheduled.consilium-moot"]
    );
    assert_eq!(
        pack.events[3]
            .prereqs
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>(),
        [
            "event.scheduled.cabal-session",
            "event.scheduled.consilium-moot",
        ],
        "multi-prereq list exercises the §3.6 condition list"
    );
    // Resource reqs honor the item.* convention with explicit qty (§2.0 item 4).
    let reqs: Vec<(&str, Option<u32>)> = pack
        .events
        .iter()
        .flat_map(|e| e.resource_reqs.iter())
        .map(|r| (r.id.as_str(), r.qty))
        .collect();
    assert_eq!(
        reqs,
        vec![
            ("item.catalog.grimoire", Some(1)),
            ("item.catalog.rote-supernal-vision", Some(1)),
            ("item.catalog.focused-item", Some(2)),
            ("item.catalog.rote-control-light", Some(1)),
        ],
        "resource reqs resolve to T4 catalog items"
    );
    // Year-1 containment + the omen anchored to its festival, re-derived from
    // the declared calendar structure (no trusted constants).
    let (_, structure) = &pack.calendars[0];
    let year_len = structure.year_length() as i64;
    for e in &pack.events {
        assert!(
            (0..year_len).contains(&e.scheduled_date.day_number()),
            "event {} scheduled inside year 1",
            e.event_id
        );
    }
    let fest = structure
        .festivals
        .iter()
        .find(|f| f.name == "festival.seachange-remembrance")
        .expect("seachange festival declared (T3 pin above)");
    assert_eq!(
        pack.events[0].scheduled_date,
        serious_tavern::calendar::Ymd {
            year: 1,
            month: fest.month,
            day: fest.day
        }
        .to_date(structure)
        .expect("festival date composes"),
        "omen lands on festival.seachange-remembrance"
    );

    // T4 state: characters.json carries the fixed 12-entry roster
    // (t4-spec-A §2): the 5 PCs in the load-bearing order that the
    // Consilium and cabal member lists mirror, plus the sample sleeper
    // and six creature statblocks.
    assert_eq!(pack.characters.len(), 12, "T4 pins 12 characters");
    assert_eq!(
        pack.characters.iter().filter(|c| c.kind == "pc").count(),
        5,
        "5 PCs"
    );
    assert_eq!(
        pack.characters.iter().filter(|c| c.kind == "npc").count(),
        7,
        "7 NPCs"
    );
    // Roster order is load-bearing: file order pins the FULL id sequence
    // (5 PCs in cabal-member order, then the sleeper, then the creature
    // statblocks). Review LOW finding: pin the tail too, not just the PCs.
    let roster: Vec<&str> = vec![
        "char.pc.mage-acanthus",
        "char.pc.mage-mastigos",
        "char.pc.mage-moros",
        "char.pc.mage-obrimos",
        "char.pc.mage-thyrsus",
        "char.npc.sleeper",
        "char.npc.creature-acamoth",
        "char.npc.creature-wrath-of-aaron-magnus",
        "char.npc.creature-elton-owens",
        "char.npc.creature-marmorean-myrmidon",
        "char.npc.creature-genius-territorialis",
        "char.npc.creature-hound-of-hampton-heath",
    ];
    let char_ids: Vec<&str> = pack.characters.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        &char_ids[..],
        &roster[..],
        "full roster order is load-bearing (PCs, sleeper, creatures)"
    );
    let pc_labels: Vec<&str> = pack
        .characters
        .iter()
        .take(5)
        .map(|c| c.label.as_str())
        .collect();
    assert_eq!(
        pc_labels,
        [
            "Iris Calloway",
            "Dmitri Sokolov",
            "Eleanor Crane",
            "Rafael Ortiz",
            "Bethan Price"
        ],
        "PC labels per the roster contract"
    );
    // Structural pins: kind agrees with the id kind segment (the store
    // gate, mirrored at load); the six creatures carry a statblock blob
    // and empty scores (statblocks, not tracker bodies).
    assert!(
        pack.characters.iter().all(|c| c.kind == c.id.kind()),
        "character kind matches its id kind segment"
    );
    let creatures: Vec<_> = pack
        .characters
        .iter()
        .filter(|c| c.id.as_str().starts_with("char.npc.creature-"))
        .collect();
    assert_eq!(creatures.len(), 6, "six creature statblocks");
    assert!(
        creatures.iter().all(|c| {
            c.body.get("statblock").is_some()
                && c.body
                    .get("scores")
                    .and_then(|v| v.as_object())
                    .is_some_and(|o| o.is_empty())
        }),
        "creatures carry a statblock blob and empty scores"
    );

    // T4 state: items.json carries the 5-entry sample catalog
    // (t4-spec-B §2): grimoire + focused item + artifact + two rotes at
    // different ratings; every resclass_ref is null (grammar-only seam,
    // T5 precedent — never ref-collected).
    assert_eq!(pack.items.len(), 5, "T4 pins 5 items");
    let item_ids: Vec<&str> = pack.items.iter().map(|i| i.catalog_id.as_str()).collect();
    assert_eq!(
        item_ids,
        [
            "item.catalog.grimoire",
            "item.catalog.focused-item",
            "item.catalog.artifact",
            "item.catalog.rote-supernal-vision",
            "item.catalog.rote-control-light",
        ],
        "sample catalog ids in spec order"
    );
    assert!(
        pack.items.iter().all(|i| !i.name.is_empty()),
        "item names non-empty (store EmptyName gate)"
    );
    assert!(
        pack.items.iter().all(|i| i.resclass_ref.is_none()),
        "resclass_ref null on every item"
    );

    // T4 state: orgs.json carries the 7 orgs (t4-spec-B §3): the 5 global
    // Orders (unmembered, unstocked, unanchored), the local Consilium
    // (roster-ordered members, anchored at the Great House), and the
    // sample cabal (roster-ordered members + stock incl. the qty-0 entry).
    assert_eq!(pack.orgs.len(), 7, "T4 pins 7 orgs");
    let org_kind_count = |k: &str| pack.orgs.iter().filter(|o| o.kind == k).count();
    assert_eq!(org_kind_count("order"), 5, "5 Orders");
    assert_eq!(org_kind_count("consilium"), 1, "1 Consilium");
    assert_eq!(org_kind_count("cabal"), 1, "1 cabal");
    let org = |id: &str| {
        pack.orgs
            .iter()
            .find(|o| o.id.as_str() == id)
            .unwrap_or_else(|| panic!("org {id} declared"))
    };
    for slug in [
        "adamantine-arrow",
        "free-council",
        "guardians-of-the-veil",
        "mysterium",
        "silver-ladder",
    ] {
        let o = org(&format!("org.order.{slug}"));
        assert!(o.members.is_empty(), "order {slug} asserts no members");
        assert!(o.stock.is_empty(), "order {slug} stocks nothing");
        assert!(o.scope_anchor.is_none(), "order {slug} is unanchored");
        assert!(
            !o.cohesion_level.is_empty(),
            "order {slug} cohesion level non-empty"
        );
    }
    let consilium = org("org.consilium.boston");
    let consilium_members: Vec<&str> = consilium.members.iter().map(|m| m.as_str()).collect();
    assert_eq!(
        consilium_members,
        &roster[..5],
        "Consilium members mirror the PC roster order"
    );
    assert_eq!(
        consilium.scope_anchor.as_ref().map(|a| a.as_str()),
        Some("scope.locale.great-house"),
        "Consilium anchors at the Great House"
    );
    assert!(consilium.stock.is_empty(), "Consilium stocks nothing");
    let cabal = org("org.cabal.lamplight-protocol");
    let cabal_members: Vec<&str> = cabal.members.iter().map(|m| m.as_str()).collect();
    assert_eq!(
        cabal_members,
        &roster[..5],
        "cabal members mirror the PC roster order"
    );
    let stock: Vec<(&str, i64)> = cabal
        .stock
        .iter()
        .map(|s| (s.item_ref.as_str(), s.qty))
        .collect();
    assert_eq!(
        stock,
        [
            ("item.catalog.grimoire", 1),
            ("item.catalog.focused-item", 1),
            ("item.catalog.artifact", 0),
        ],
        "cabal stock incl. the qty-0 boundary entry"
    );
    assert!(
        cabal.scope_anchor.is_none(),
        "cabal is unanchored (T3 declares no sanctum)"
    );

    // T4 acceptance: zero dangling refs. Dangling refs are non-fatal at
    // load (policy §1.2) but FATAL at story creation, so the pack must be
    // ref-clean: the pack-wide report covers every collected ref (entry
    // refs, module ids, scope parents, org members, org stock item_refs,
    // org scope anchors, event prereqs/resource reqs/anchors) and must be
    // empty. The org-specific resolutions
    // are pinned explicitly so a future regression names the org and ref,
    // not the report.
    assert!(loaded.dangling.is_empty(), "dangling report must be empty");
    let known_chars: Vec<&str> = char_ids.clone();
    let known_items: Vec<&str> = item_ids.clone();
    let known_scopes: Vec<&str> = pack.scope_instances.iter().map(|i| i.id.as_str()).collect();
    for o in &pack.orgs {
        for m in &o.members {
            assert!(
                known_chars.contains(&m.as_str()),
                "org {} member ref {} resolves to a character",
                o.id,
                m
            );
        }
        for s in &o.stock {
            assert!(
                known_items.contains(&s.item_ref.as_str()),
                "org {} stock ref {} resolves to a catalog item",
                o.id,
                s.item_ref
            );
        }
        if let Some(a) = &o.scope_anchor {
            assert!(
                known_scopes.contains(&a.as_str()),
                "org {} scope anchor {} resolves to a scope instance",
                o.id,
                a
            );
        }
    }

    // Content identity (D7): sha256 hex, present on every successful load.
    assert_eq!(loaded.content_hash.len(), 64);
    assert!(loaded.content_hash.chars().all(|c| c.is_ascii_hexdigit()));
}
