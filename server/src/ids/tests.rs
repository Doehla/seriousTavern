//! Unit tests for the ids module (split from the former flat file).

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

// 7. Registration: built-ins validate, unknown rejects, register extends.
#[test]
fn registration_semantics() {
    let registry = DomainRegistry::with_builtins();
    for domain in BUILTIN_DOMAINS {
        let parsed = id(&format!("{domain}.npc.x"));
        assert!(
            registry.validate(&parsed).is_ok(),
            "{domain} should validate"
        );
        assert!(registry.contains(domain));
    }
    // unknown domain ⇒ UnregisteredDomain
    let parsed = id("widget.part.x");
    assert_eq!(
        registry.validate(&parsed),
        Err(IdError::UnregisteredDomain {
            domain: "widget".to_string(),
        }),
    );
    // register is the extension API; extension is additive
    let extended = registry.register("widget").unwrap();
    assert!(extended.validate(&parsed).is_ok());
    for domain in BUILTIN_DOMAINS {
        assert!(extended.contains(domain));
    }
    // bad-grammar register rejected
    assert_eq!(
        registry.register("Wi dget"),
        Err(IdError::malformed(
            "Wi dget",
            MalformedReason::BadDomainSegment
        )),
    );
    // re-registering a known domain is a no-op (idempotent)
    assert!(registry.register("char").unwrap().contains("char"));
    // empty registry rejects everything
    let empty = DomainRegistry::empty();
    assert_eq!(
        empty.validate(&id("char.npc.x")),
        Err(IdError::UnregisteredDomain {
            domain: "char".to_string(),
        }),
    );
}

// 7b. Phase 2/3 extensions (§3/§4, tasks 0006-T1/0007-T1): the builtin
//     domain set is exactly 20 incl. cal/pred/resclass/rel. The count is
//     pinned here so the semantic tests above can keep iterating
//     BUILTIN_DOMAINS unbroken.
#[test]
fn builtin_domain_set_extended_to_20() {
    assert_eq!(BUILTIN_DOMAINS.len(), 20);
    let registry = DomainRegistry::with_builtins();
    for domain in ["cal", "pred", "resclass", "rel"] {
        assert!(registry.contains(domain), "{domain} should be registered");
    }
    // new members validate through the registry (sample kinds per §3/§4)
    for raw in [
        "cal.standard.x",
        "pred.event_state.x",
        "resclass.grain.x",
        "rel.edge.x",
    ] {
        assert!(registry.validate(&id(raw)).is_ok(), "{raw} should validate");
    }
}

// 8. IdIndex: unique inserts, duplicate rejection, batch abort.
#[test]
fn id_index_uniqueness() {
    let a = id("char.npc.jane-doe");
    let b = id("char.npc.john-doe");
    let index = IdIndex::default();
    assert!(index.is_empty());
    let index = index.insert(&a).unwrap();
    assert_eq!(index.len(), 1);
    assert!(index.contains(&a));
    assert!(!index.contains(&b));
    let index = index.insert(&b).unwrap();
    assert_eq!(index.len(), 2);
    // duplicate ⇒ DuplicateId naming the id
    assert_eq!(
        index.insert(&a),
        Err(IdError::DuplicateId { id: a.clone() })
    );
    // index_ids aborts on first duplicate (input order)
    let batch = [a.clone(), b.clone(), a.clone()];
    assert_eq!(
        index_ids(batch.iter()),
        Err(IdError::DuplicateId { id: a.clone() }),
    );
    let one = [b.clone()];
    assert_eq!(index_ids(one.iter()).unwrap().len(), 1);
}

// 9. Classification: live/tombstoned/unknown, mixed report, tombstone-wins.
#[test]
fn classification_and_report() {
    let live_id = id("char.npc.alive");
    let tomb_id = id("char.npc.retired-one");
    let missing_id = id("char.npc.gone");
    let live = index_ids([&live_id]).unwrap();
    let tombstoned = index_ids([&tomb_id]).unwrap();
    assert_eq!(
        classify_ref(&live_id, &live, &tombstoned),
        RefStatus::Resolved
    );
    assert_eq!(
        classify_ref(&tomb_id, &live, &tombstoned),
        RefStatus::Retired
    );
    assert_eq!(
        classify_ref(&missing_id, &live, &tombstoned),
        RefStatus::Missing
    );
    // tombstone wins over live (overlap is a data bug, reported as retired)
    let overlap_live = index_ids([&live_id]).unwrap();
    let overlap_tomb = index_ids([&live_id]).unwrap();
    assert_eq!(
        classify_ref(&live_id, &overlap_live, &overlap_tomb),
        RefStatus::Retired,
    );
    // mixed set ⇒ report contains exactly the unresolved ids, correct status
    let refs = [&missing_id, &live_id, &tomb_id, &missing_id];
    let report = find_dangling(refs, &live, &tombstoned);
    assert_eq!(
        report.entries,
        vec![
            DanglingEntry {
                id: tomb_id.clone(),
                status: RefStatus::Retired,
            },
            DanglingEntry {
                id: missing_id.clone(),
                status: RefStatus::Missing,
            },
        ],
    );
    // empty input never panics; empty report renders empty
    let empty = find_dangling([], &live, &tombstoned);
    assert!(empty.is_empty());
    assert_eq!(empty.render(), "");
}

// 10. Apply-time gate: rejects everything not in the live set.
#[test]
fn apply_gate_rejects_unresolved() {
    let a = id("char.npc.alice");
    let b = id("char.npc.bob");
    let gone = id("char.npc.gone");
    let retired = id("char.npc.retired");
    let live = index_ids([&a]).unwrap();
    // all-resolved ⇒ Ok
    assert!(check_apply_refs([&a], &live).is_ok());
    // missing ids named in error, sorted, deduped across repeated refs;
    // retired ids reject at apply time too
    let refs = [&gone, &b, &gone, &retired];
    assert_eq!(
        check_apply_refs(refs, &live),
        Err(IdError::UnresolvedRefs {
            missing: vec![b.clone(), gone.clone(), retired.clone()],
        }),
    );
    // retired-only ref ⇒ rejected
    assert_eq!(
        check_apply_refs([&retired], &live),
        Err(IdError::UnresolvedRefs {
            missing: vec![retired.clone()],
        }),
    );
}

// 11. Determinism: shuffled input yields byte-equal output; repeated
//     calls give equal errors/reports; APIs take/return ids only.
#[test]
fn determinism() {
    let a = id("char.npc.alice");
    let b = id("char.npc.bob");
    let tomb = id("item.catalog.old-rat");
    let gone = id("lore.item.ghost-key");
    let live = index_ids([&a, &b]).unwrap();
    let tombstoned = index_ids([&tomb]).unwrap();

    let forward = find_dangling([&tomb, &gone, &b], &live, &tombstoned);
    let shuffled = find_dangling([&gone, &b, &tomb], &live, &tombstoned);
    assert_eq!(forward, shuffled);
    assert_eq!(forward.render(), shuffled.render());
    // entries sorted by (status, id): retired before missing
    assert_eq!(
        forward
            .entries
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec![tomb.as_str(), gone.as_str()],
    );
    // render names every unresolved id and status, one line each
    assert_eq!(
        forward.render(),
        "- item.catalog.old-rat: retired\n- lore.item.ghost-key: missing\n",
    );
    // repeated calls give equal errors
    let refs = [&gone, &b, &gone];
    assert_eq!(check_apply_refs(refs, &live), check_apply_refs(refs, &live));
    // repeated parse failures give equal errors
    assert_eq!(EntityId::parse("bad..id"), EntityId::parse("bad..id"));
}
