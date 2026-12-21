use super::*;

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).unwrap_or_else(|e| panic!("expected {raw:?} to parse: {e}"))
}

// 1. Valid ids parse: all §1.2 examples, kind with digit/underscore,
//    and a slug whose later hyphen part starts with a digit.
#[test]
fn valid_ids_parse() {
    for raw in [
        "char.npc.jane-doe",
        "lore.item.silver-key",
        "item.catalog.ration",
        "event.scheduled.harvest-fair",
        "org.guild.thieves-market",
        "char.npc_2.x",          // kind with digit/underscore
        "item.catalog.ration-2", // later slug part starting with a digit
        "char.npc.jane-2nd",
    ] {
        assert_eq!(EntityId::parse(raw).unwrap().as_str(), raw);
    }
}

// 2. Invalid segment counts.
#[test]
fn wrong_segment_count_rejected() {
    for raw in ["", "a", "a.b", "a.b.c.d"] {
        assert_eq!(
            EntityId::parse(raw),
            Err(IdError::malformed(raw, MalformedReason::WrongSegmentCount)),
            "expected {raw:?} to be rejected",
        );
    }
}

// 3. Empty segments (leading/trailing/consecutive dots).
#[test]
fn empty_segments_rejected() {
    for raw in [".a.b", "a..b", "a.b."] {
        assert_eq!(
            EntityId::parse(raw),
            Err(IdError::malformed(raw, MalformedReason::EmptySegment)),
            "expected {raw:?} to be rejected",
        );
    }
    assert!(EntityId::parse("a.b.c").is_ok());
    // 4 segments with an interior empty part: the segment-count check
    // runs first, so this is rejected as WrongSegmentCount (§1.2 grammar).
    assert_eq!(
        EntityId::parse("a..b.c"),
        Err(IdError::malformed(
            "a..b.c",
            MalformedReason::WrongSegmentCount
        )),
        "expected \"a..b.c\" to be rejected",
    );
}

// 4. Domain/kind grammar: uppercase, digits-first, hyphen, whitespace,
//    unicode all rejected; underscore legal.
#[test]
fn domain_and_kind_grammar() {
    for (raw, reason) in [
        ("Char.npc.x", MalformedReason::BadDomainSegment),
        ("1char.npc.x", MalformedReason::BadDomainSegment),
        ("n-pc.npc.x", MalformedReason::BadDomainSegment),
        ("ch ar.npc.x", MalformedReason::BadDomainSegment),
        ("café.npc.x", MalformedReason::BadDomainSegment),
        ("char.NPC.x", MalformedReason::BadKindSegment),
        ("char.1npc.x", MalformedReason::BadKindSegment),
        ("char.n-pc.x", MalformedReason::BadKindSegment),
        ("char.ch ar.x", MalformedReason::BadKindSegment),
        ("char.café.x", MalformedReason::BadKindSegment),
    ] {
        assert_eq!(EntityId::parse(raw), Err(IdError::malformed(raw, reason)));
    }
    assert!(EntityId::parse("char_x.npc_2.y").is_ok());
}

// 5. Slug kebab rules.
#[test]
fn slug_kebab_rules() {
    for raw in [
        "char.npc.jane--doe", // consecutive hyphens
        "char.npc.-jane",     // leading hyphen
        "char.npc.jane-",     // trailing hyphen
        "char.npc.Jane",      // uppercase
        "char.npc.jane_doe",  // underscore illegal in slug
        "char.npc.1jane",     // digit-start first part
        "char.npc.jañe",      // unicode
        "char.npc.ja-ne-",    // trailing hyphen after valid part
    ] {
        assert_eq!(
            EntityId::parse(raw),
            Err(IdError::malformed(raw, MalformedReason::BadSlugSegment)),
            "expected {raw:?} to be rejected",
        );
    }
    assert!(EntityId::parse("char.npc.jane-doe-2").is_ok());
    assert!(EntityId::parse("item.catalog.ration-2").is_ok());
}

// 6. Accessors round-trip.
#[test]
fn accessors_round_trip() {
    let parsed = id("org.guild.thieves-market");
    assert_eq!(parsed.as_str(), "org.guild.thieves-market");
    assert_eq!(parsed.domain(), "org");
    assert_eq!(parsed.kind(), "guild");
    assert_eq!(parsed.slug(), "thieves-market");
}

// Display strings pinned explicitly (previously only pinned at
// integration level through the full stack).
#[test]
fn error_display_strings_are_pinned() {
    assert_eq!(
        MalformedReason::WrongSegmentCount.to_string(),
        "expected exactly 3 dot-separated segments"
    );
    assert_eq!(
        MalformedReason::EmptySegment.to_string(),
        "segment is empty"
    );
    assert_eq!(
        MalformedReason::BadDomainSegment.to_string(),
        "invalid domain segment"
    );
    assert_eq!(
        MalformedReason::BadKindSegment.to_string(),
        "invalid kind segment"
    );
    assert_eq!(
        MalformedReason::BadSlugSegment.to_string(),
        "invalid slug segment"
    );
    assert_eq!(
        EntityId::parse("bad").unwrap_err().to_string(),
        "invalid id \"bad\": expected exactly 3 dot-separated segments"
    );
}

#[test]
fn serde_round_trip() {
    let id = id("char.npc.jane-doe");
    let json = serde_json::to_string(&id).unwrap();
    assert_eq!(json, "\"char.npc.jane-doe\"");
    assert_eq!(serde_json::from_str::<EntityId>(&json).unwrap(), id);
    assert!(serde_json::from_str::<EntityId>("\"bad..id\"").is_err());
}

const GOOD_IDS: [&str; 10] = [
    "char.npc.jane-doe",
    "lore.item.silver-key",
    "item.catalog.ration",
    "event.scheduled.harvest-fair",
    "org.guild.thieves-market",
    "char.npc_2.x",          // kind with digit/underscore
    "item.catalog.ration-2", // later slug part starting with a digit
    "char.npc.jane-2nd",
    "char.npc.jane-doe-2",
    "rule.tracker.readiness",
];
const BAD_IDS: [&str; 16] = [
    "",
    "a",
    "a.b",
    "a.b.c.d",
    ".a.b",
    "a..b",
    "a.b.",
    "a..b.c",
    "Char.npc.x",
    "1char.npc.x",
    "n-pc.npc.x",
    "ch ar.npc.x",
    "café.npc.x",
    "char.npc.jane--doe",
    "char.npc.-jane",
    "char.npc.jane_doe",
];

#[test]
fn entity_id_pattern_pins_the_validator() {
    let re = regex::Regex::new(ENTITY_ID_PATTERN).unwrap();
    for good in GOOD_IDS {
        assert!(EntityId::parse(good).is_ok(), "{good:?} must parse");
        assert!(re.is_match(good), "pattern must accept {good:?}");
    }
    for bad in BAD_IDS {
        assert!(EntityId::parse(bad).is_err(), "{bad:?} must be rejected");
        assert!(!re.is_match(bad), "pattern must reject {bad:?}");
    }
}

#[test]
fn segment_patterns_pin_the_segment_validators() {
    let word = regex::Regex::new(WORD_SEGMENT_PATTERN).unwrap();
    let slug = regex::Regex::new(SLUG_SEGMENT_PATTERN).unwrap();
    for s in ["char", "npc_2", "cal", "resclass"] {
        assert!(word.is_match(s), "{s:?} must match word grammar");
    }
    for s in ["Char", "1char", "n-pc", "ch ar", "café", "_x", ""] {
        assert!(!word.is_match(s), "{s:?} must not match word grammar");
    }
    for s in [
        "jane-doe",
        "ration-2",
        "jane-2nd",
        "readiness",
        "focused-item",
    ] {
        assert!(slug.is_match(s), "{s:?} must match slug grammar");
    }
    for s in [
        "jane--doe",
        "-jane",
        "jane-",
        "Jane",
        "jane_doe",
        "1jane",
        "jañe",
    ] {
        assert!(!slug.is_match(s), "{s:?} must not match slug grammar");
    }
}
