//! The §1.2 id grammar: the [`EntityId`] grammar newtype, its named errors
//! ([`IdError`], [`MalformedReason`]), the segment validators, and the
//! canonical JSON-Schema id pattern constants — single-sourced here for the
//! server crate and the MCP crates (task 0015-T0). Parse-vs-validate split:
//! parse checks grammar only; registration layers on in the server's ids
//! module. Hand-rolled per the minimal-deps house rule (docs/code_rust.md).

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

// --- identity -------------------------------------------------------------

/// Validated `<domain>.<kind>.<slug>` id (§1.2); canonical string newtype.
///
/// Ids are immutable once assigned and stable across campaign
/// materialization (§1.2). Ordering is lexicographic over the raw string,
/// which gives deterministic sorting in reports and error payloads.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntityId(String);

impl EntityId {
    /// Parse + grammar-validate only; registration-independent (chronicle
    /// and refs may parse ids without a registry; §1.2 validation rules).
    pub fn parse(raw: &str) -> Result<Self, IdError> {
        let segments: Vec<&str> = raw.split('.').collect();
        if segments.len() != 3 {
            return Err(IdError::malformed(raw, MalformedReason::WrongSegmentCount));
        }
        if segments.iter().any(|segment| segment.is_empty()) {
            return Err(IdError::malformed(raw, MalformedReason::EmptySegment));
        }
        if !is_word_segment(segments[0]) {
            return Err(IdError::malformed(raw, MalformedReason::BadDomainSegment));
        }
        if !is_word_segment(segments[1]) {
            return Err(IdError::malformed(raw, MalformedReason::BadKindSegment));
        }
        if !is_slug_segment(segments[2]) {
            return Err(IdError::malformed(raw, MalformedReason::BadSlugSegment));
        }
        Ok(Self(raw.to_string()))
    }

    /// The canonical string form of the id.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The domain segment (re-splits the stored string).
    pub fn domain(&self) -> &str {
        self.segment(0)
    }

    /// The kind segment (re-splits the stored string).
    pub fn kind(&self) -> &str {
        self.segment(1)
    }

    /// The slug segment (re-splits the stored string).
    pub fn slug(&self) -> &str {
        self.segment(2)
    }

    /// Re-splits the stored string; parse guarantees three non-empty
    /// segments, so the index is always in range.
    fn segment(&self, index: usize) -> &str {
        self.0.split('.').nth(index).unwrap_or_default()
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// --- serde impl (§1.2 ids travel as JSON strings; NIT-1 relocation from
// orgs/types.rs — the type's natural home; T5 is the second consumer) ---

/// `EntityId` serializes as its canonical string form; deserialization
/// re-runs the §1.2 grammar (a malformed stored id refuses loudly via
/// the caller's named error, never silently defaults). The impl lives
/// with the type so every module with typed serde blobs (orgs
/// structure/cohesion blobs, items) gets it for free — additive, no
/// per-module impl needed.
impl Serialize for EntityId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for EntityId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        EntityId::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Mirrors `^[a-z][a-z0-9_]*$` — the domain/kind segment grammar (§1.2).
/// ASCII-only char classes ⇒ uppercase, unicode, whitespace fail by
/// construction; underscore is legal here but not in slugs.
pub fn is_word_segment(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {
            chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        }
        _ => false,
    }
}

/// Mirrors `^[a-z][a-z0-9]*(-[a-z0-9]+)*$` — the kebab-case slug grammar
/// (§1.2). Hyphen-split with no empty parts (kills leading/trailing/
/// consecutive hyphens); the first part is a word segment minus underscore,
/// later parts are `[a-z0-9]+` and may start with a digit.
pub fn is_slug_segment(s: &str) -> bool {
    let mut parts = s.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if !is_word_segment(first) || first.contains('_') {
        return false;
    }
    parts.all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

// --- canonical JSON-Schema pattern constants (task 0015-T1) ---------------
// Written for JSON Schema `pattern` (ECMA-262): anchored, so a pattern
// match = full-string match. Embedded into schemas via serde_json (which
// re-escapes the backslashes); never hand-concatenated into JSON text.
// Pinned against the validators by the tests below — if one changes, both
// must change in the same commit.

/// §1.2 word-segment grammar (id `domain` + `kind` segments, content-file
/// `kind`/`parent_kind`, manifest game slugs): mirrors `is_word_segment`.
pub const WORD_SEGMENT_PATTERN: &str = "^[a-z][a-z0-9_]*$";

/// §1.2 kebab-case slug grammar (id `slug` segment): mirrors
/// `is_slug_segment`.
pub const SLUG_SEGMENT_PATTERN: &str = "^[a-z][a-z0-9]*(-[a-z0-9]+)*$";

/// §1.2 full entity id `<domain>.<kind>.<slug>`: the composition of the
/// two segment grammars above; mirrors `EntityId::parse` grammar rules.
pub const ENTITY_ID_PATTERN: &str =
    "^[a-z][a-z0-9_]*\\.[a-z][a-z0-9_]*\\.[a-z][a-z0-9]*(-[a-z0-9]+)*$";

// --- errors (hand-rolled; minimal-deps house rule, docs/code_rust.md) -----

/// Why a raw id string failed grammar validation (§1.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MalformedReason {
    WrongSegmentCount,
    EmptySegment,
    BadDomainSegment,
    BadKindSegment,
    BadSlugSegment,
}

impl fmt::Display for MalformedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::WrongSegmentCount => "expected exactly 3 dot-separated segments",
            Self::EmptySegment => "segment is empty",
            Self::BadDomainSegment => "invalid domain segment",
            Self::BadKindSegment => "invalid kind segment",
            Self::BadSlugSegment => "invalid slug segment",
        };
        f.write_str(message)
    }
}

impl std::error::Error for MalformedReason {}

/// Every way an id can be rejected or fail to resolve. Structured variants
/// let callers (and tests) assert on `reason`/named ids without string
/// matching; Display messages are deterministic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdError {
    /// Grammar failure; `raw` is the rejected string, verbatim.
    Malformed {
        raw: String,
        reason: MalformedReason,
    },
    /// The id's domain segment is not registered (§1.2 domains).
    UnregisteredDomain { domain: String },
    /// An id was assigned twice; the triple is unique per campaign store.
    DuplicateId { id: EntityId },
    /// Apply-time: refs that do not resolve against live ids, sorted and
    /// deduped (§1.2 dangling-ID policy; retired ids reject here too).
    UnresolvedRefs { missing: Vec<EntityId> },
}

impl IdError {
    pub fn malformed(raw: &str, reason: MalformedReason) -> Self {
        Self::Malformed {
            raw: raw.to_string(),
            reason,
        }
    }
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { raw, reason } => write!(f, "invalid id {raw:?}: {reason}"),
            Self::UnregisteredDomain { domain } => write!(f, "unregistered domain {domain:?}"),
            Self::DuplicateId { id } => write!(f, "duplicate id {id}"),
            Self::UnresolvedRefs { missing } => {
                let names: Vec<String> = missing.iter().map(ToString::to_string).collect();
                write!(f, "unresolved references: {}", names.join(", "))
            }
        }
    }
}

impl std::error::Error for IdError {}

#[cfg(test)]
mod tests {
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
}
